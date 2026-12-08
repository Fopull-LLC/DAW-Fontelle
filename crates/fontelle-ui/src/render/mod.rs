//! The `wgpu` device and the scene that gets drawn onto it (TDD §16.2).
//!
//! Two things live here, and the split is deliberate:
//!
//! - [`draw_window`] is a **pure function of the theme, the layout and the
//!   text**: it puts shapes into a `vello::Scene` and touches no GPU state. So
//!   it can be rendered and inspected without a window, which is what
//!   `tests/render_headless.rs` does.
//! - [`GpuContext`] and [`Headless`] are the two places a scene turns into
//!   pixels — onto a window's surface, and into memory.
//!
//! `vello` is the vector path (§16.2). If it proves troublesome the documented
//! fallback is direct `wgpu` pipelines with `lyon`; keeping the scene building
//! separate from the device is also what would make that swap a rewrite of one
//! function rather than of the crate.

mod analyze;
mod analyze_pages;
mod bridge;
mod people;
pub mod singer_panel;
pub mod soundfont_suite;
mod theme_editor;
pub mod vocal;

pub use analyze::{AnalyzeChrome, analyze_style, lay_out_analyze, shape_analyze};
pub use bridge::SkyFrame;
pub use theme_editor::theme_editor_words;

use vello::kurbo::{Affine, BezPath, Point, Rect as KRect, RoundedRect, RoundedRectRadii, Stroke};
use vello::peniko::{BlendMode, Fill};
use vello::util::RenderContext;
use vello::wgpu;
use vello::{AaConfig, RenderParams, Renderer, RendererOptions, Scene};

use fontelle_model::{Arena, Note};
use fontelle_types::{NoteId, Tick};

use crate::canvas::{
    BrowserHit, BrowserLayout, InstrumentLayout, InstrumentView, LaneProperty, ParamKind, RackHit,
    RackLayout, RollControl, RollLayout, RollView, SnapDivision, TimelineControl, TimelineLayout,
    TimelineToolbar, TimelineView, Tool, ToolbarLayout, choice_index, clip_rect, lane_baseline_y,
    lane_to_y, lane_y_of_value, tick_to_x, timeline_tick_to_x, timeline_visible_ticks,
    visible_keys, visible_lanes, visible_ticks,
};
use crate::document::{
    ChannelInfo, ClipInfo, GhostFilter, GhostNote, LaneInfo, LibraryEntry, LibraryKind,
};
use crate::layout::{EditorTab, EditorTabs, PanelLayout, Rect, WindowLayout};
use crate::text::{Labels, TextLayout};
use crate::theme::{Color, Theme};
use crate::transport::{
    Meter, TransportBarLayout, TransportHit, TransportView, meter_fill, playhead_x,
};

/// The overlays that say what happened to the document as a whole.
#[derive(Debug, Clone, Copy, Default)]
pub struct Notices<'a> {
    /// A bounce running beside the window: what it is, and how far it has
    /// got (`None` while that is not known). See
    /// [`crate::canvas::job_card_layout`].
    pub job: Option<(&'a str, Option<f32>)>,
    /// "Saved!" at one moment of its rise. See [`crate::canvas::saved_flash`].
    pub saved: Option<crate::canvas::SavedFlash>,
    /// The save-before-leaving prompt's question, while it is up. Drawn over
    /// everything, like the confirm. See
    /// [`crate::canvas::save_prompt_layout`].
    pub save_prompt: Option<&'a str>,
    /// The Share panel, while it is open (`docs/collab-plan.md` §10.1).
    pub share: Option<ShareNotice<'a>>,
    /// A session's question — the join's, a fetch's — over everything.
    pub question: Option<QuestionNotice<'a>>,
    /// While this studio is in a session: the host's colour, for the dot on
    /// the Share button.
    pub sharing: Option<u8>,
    /// Somebody has said something this person has not read: a second dot.
    pub chat_unread: bool,
    /// The theme editor's cards, and whether the code card's caret is on
    /// its lit half.
    pub theme_editor: Option<(&'a crate::app::theme_editor::ThemeEditor, bool)>,
}

/// What the Share panel says. See [`crate::canvas::share_panel_layout`].
#[derive(Debug, Clone, Copy)]
pub struct ShareNotice<'a> {
    pub role: crate::canvas::ShareRole,
    pub code: Option<&'a str>,
    pub peers: &'a [crate::document::SessionPeer],
    pub status: &'a str,
    /// What the song uses that this computer has not got (F91).
    pub missing: &'a [crate::document::MissingItem],
    /// Whom this studio is following, by their number.
    pub following: Option<u16>,
    /// The session's chat, oldest first.
    pub chat: &'a [crate::document::SaidLine],
    /// The host's three locks: whether a password is on (never what it is),
    /// *Ask first*, *Lock*.
    pub password_on: bool,
    pub ask_first: bool,
    pub locked: bool,
}

/// A question with its answers, the safe one first and weighted. See
/// [`crate::canvas::choice_prompt_layout`].
#[derive(Debug, Clone, Copy)]
pub struct QuestionNotice<'a> {
    pub lines: &'a [String],
    pub buttons: &'a [String],
    pub default: usize,
}

/// Everything the window draws that had to be shaped or measured first.
///
/// Text shaping needs a mutable `FontSystem`, and [`draw_window`] is a pure
/// function of its inputs — so whatever needs shaping is shaped by the caller
/// and handed over already positioned. That split is what keeps the whole
/// picture testable off a GPU and off a window.
pub struct Chrome<'a> {
    pub panel_title: &'a TextLayout,
    /// Everybody else in a session, where they are (`canvas::person_marks`).
    pub people: &'a [crate::canvas::Marks],
    /// The theme's pictures, decoded, by [`crate::theme::BackdropPanel`]:
    /// the arrangement's, the roll's and the mixer's, each with how strongly
    /// it shows.
    pub backdrops: PanelBackdrops,
    pub transport: TransportChrome<'a>,
    /// The editor column's contents. `None` draws an empty panel — which is
    /// what a window with no clip open shows.
    pub roll: Option<RollChrome<'a>>,
    /// The mixer, likewise.
    pub mixer: Option<MixerChrome<'a>>,
    /// The editor column's two tabs, and which of them is on. The instrument,
    /// the effect and the automation curve are windows of their own — see
    /// [`draw_editor_window`].
    pub tabs: EditorTabs,
    pub tab: EditorTab,
    /// Which tab the pointer is over.
    pub hover_tab: Option<EditorTab>,
    /// The channel rack down the left. `None` when there is no studio behind
    /// the window at all, and `None` when the panel is showing its other tab.
    pub rack: Option<RackChrome<'a>>,
    /// The prefab list, when that is the tab showing (TDD §10.5). Exactly one
    /// of this and [`rack`](Self::rack) is `Some` while there is a studio —
    /// they are one panel.
    pub prefabs: Option<PrefabChrome<'a>>,
    pub browser: Option<BrowserChrome<'a>>,
    /// The arrangement above the editor. `None` when it is hidden.
    pub timeline: Option<TimelineChrome<'a>>,
    /// The browser panel's heading, carrying the count of what is in the bank —
    /// so "how many soundfonts have I got" needs no line of its own.
    pub browser_title: &'a str,
    /// Everything that had to be shaped: bar numbers, key names, channel and
    /// soundfont names, the toolbar's captions. Looked up by the string being
    /// drawn, because that is the only key both sides can agree on without the
    /// pure half of the renderer owning a font system.
    pub labels: &'a Labels,
    /// One line along the bottom of the browser: what went wrong, or where the
    /// soundfonts are meant to go.
    pub status: &'a str,
    /// A transient banner — its text and whether it offers an Undo — drawn over
    /// everything but the modal. See [`crate::canvas::toast_layout`].
    pub toast: Option<(&'a str, bool)>,
    /// How far into sight the pages, the menu and the toast are — each
    /// fades in rather than blinking in (`canvas::appear_alpha`).
    pub appear: Appear,
    /// A confirm modal's question, while one is up. Drawn last of all, over a
    /// scrim. See [`crate::canvas::confirm_layout`].
    /// The question, the confirm button's word and the other button's.
    pub confirm: Option<(&'a str, &'a str, &'a str)>,
    /// Saving and long jobs: the progress card, "Saved!", and the prompt
    /// before leaving unsaved work. See [`Notices`].
    pub notices: Notices<'a>,
    /// The hover tip, once the pointer has sat still long enough — what it
    /// says and where it goes. `None` for the great majority of frames.
    pub tooltip: Option<(&'a str, Rect)>,
    /// The right-click menu, while one is open. Drawn **last**, over
    /// everything, because that is what a menu is.
    pub menu: Option<&'a crate::canvas::ContextMenu>,
    /// The field of whatever is being typed into right now — a name prompt,
    /// the browser's search, an inline rename. `None` when nothing is.
    pub field: Option<TextFieldChrome>,
    /// A row carried out of the browser, while one is in the air. Drawn
    /// **after** the menu and the tip, because it is in hand: nothing can be
    /// on top of the thing the pointer is holding.
    pub carry: Option<CarryChrome<'a>>,
    /// The start menu, while it is up. When it is, it is the whole picture:
    /// the studio behind it is not drawn at all (see [`draw_welcome`]).
    pub welcome: Option<WelcomeChrome<'a>>,
    /// The keyboard shortcuts sheet, while it is up. Over everything, the
    /// start menu included — it is opened from both. See
    /// [`crate::canvas::keybinds_layout`].
    pub keybinds: Option<KeybindsChrome<'a>>,
    /// The guide behind `?`, while it is up: a page like the shortcuts one.
    pub help: Option<HelpChrome<'a>>,
    /// The tour's card and spotlight, while it runs. Over the studio, under
    /// the menus it opens.
    pub tour: Option<TourChrome<'a>>,
    /// The settings page, while it is up. Over the studio and under the
    /// menus, prompts and modals it opens. See
    /// [`crate::canvas::settings_page_layout`].
    pub settings_page: Option<SettingsPageChrome<'a>>,
    /// The Voicebanks page and the singer picker, while either is open.
    pub vocal_overlay: Option<vocal::VocalOverlay<'a>>,
}

/// The guide page (`canvas::guide`), as the window draws it.
pub struct HelpChrome<'a> {
    pub section: usize,
    pub scroll: f32,
    /// The chosen section's paragraphs, per page, already wrapped at
    /// [`crate::canvas::help_text_width`].
    pub paragraphs: &'a [Vec<TextLayout>],
    pub hover: Option<crate::canvas::HelpHit>,
    /// The section's clips as they are this frame.
    pub media: &'a [(crate::canvas::GuideMedia, vello::peniko::ImageData)],
}

/// The tour's card, as the window draws it.
pub struct TourChrome<'a> {
    /// The step, into [`crate::canvas::tour_steps`].
    pub step: usize,
    /// What the step points at — where the card is placed against.
    pub target: Option<Rect>,
    /// Where the ring is right now, eased from the last step's target.
    pub spot: Option<Rect>,
    /// The step's paragraphs, wrapped at [`crate::canvas::tour_text_width`].
    pub paragraphs: &'a [TextLayout],
    /// The step's choice's options, and which one is set.
    pub choices: &'a [String],
    pub chosen: Option<usize>,
    /// "3 of 12 · Arranging".
    pub steps: &'a str,
    pub hover: Option<crate::canvas::TourHit>,
    /// The step's clip as it is this frame.
    pub media: Option<&'a vello::peniko::ImageData>,
}

/// The settings page (`canvas::settings_page`), as the window draws it.
pub struct SettingsPageChrome<'a> {
    pub section: usize,
    pub scroll: f32,
    /// The host's rows: each a name and the value it is at.
    pub entries: &'a [crate::document::LibraryEntry],
    /// What each row is drawn as, parallel to `entries`.
    pub controls: &'a [crate::canvas::SettingControl],
    /// The line under each row's name, parallel to `entries`.
    pub help: &'a [String],
    /// Where the settings file is, or what went wrong writing it.
    pub status: &'a str,
    pub hover: Option<crate::canvas::SettingsPageHit>,
    /// The row the arrow keys are on, if any.
    pub focus: Option<usize>,
    /// The slider being dragged, if one is.
    pub dragging: Option<usize>,
    /// A mark beside each row, parallel to `entries`; shorter is none.
    pub badges: &'a [Option<crate::canvas::SettingBadge>],
    /// Rows to mark as new — the ones an update added, when its prompt
    /// opened the page — by index in `entries`.
    pub marked: &'a [usize],
}

/// The tag beside a row an update added.
pub const SETTING_NEW_TAG: &str = "New";

/// The shortcuts sheet (`canvas::keybinds`), as the window draws it.
pub struct KeybindsChrome<'a> {
    /// How far the list is scrolled.
    pub scroll: f32,
    /// What every rebindable row's chip says.
    pub keymap: &'a crate::canvas::Keymap,
    /// The row waiting for a new shortcut, if one is.
    pub listening: Option<crate::canvas::Action>,
    /// The rebindable row under the pointer, drawn lit so it reads as a
    /// thing a press does something to.
    pub hover: Option<crate::canvas::Action>,
    /// A line under the title in place of the usual hint — what the last
    /// rebind took from whom. Empty for none.
    pub note: &'a str,
}

/// Everything the start menu draws (`canvas::welcome`).
pub struct WelcomeChrome<'a> {
    pub layout: crate::canvas::WelcomeLayout,
    /// The name, shaped at twice the chrome's size — the one string in the
    /// window not drawn from [`Labels`], because the cache has one size.
    pub title: &'a TextLayout,
    /// "Version 0.1.0".
    pub version: &'a str,
    /// What the update check has to say — [`crate::canvas::update_line`],
    /// shaped to the column's width so a sentence wraps rather than runs.
    pub update: &'a TextLayout,
    /// The offer, when there is one.
    pub update_button: Option<&'a str>,
    /// What the recover button says, while there is something to recover —
    /// see `canvas::with_recovery`.
    pub recover_button: Option<&'a str>,
    /// The bar in the offer's slot while an archive comes down:
    /// `Some(Some(fraction))`, or `Some(None)` for a size the server did
    /// not say. See `canvas::update_progress`.
    pub progress: Option<Option<f32>>,
    pub recent: &'a [crate::document::RecentProject],
    pub hover: Option<crate::canvas::WelcomeHit>,
    /// What went wrong with the last press, if anything did. Shaped to the
    /// column like the update line.
    pub message: &'a TextLayout,
    /// The ASIO credit's words, shaped to its room, when the layout has one.
    pub asio_credit: Option<&'a TextLayout>,
    /// Which line the quiet row says, when the layout has one.
    pub notice: Option<crate::canvas::StartLine>,
}

/// A row from the browser in mid-air, and what letting go would do with it.
///
/// > *"i cant see any visuals of the thing being dragged ... please also ensure
/// > that it shows a visual of where its about to go so you know youre actually
/// > placing it right / that is a legal action before you do it."*
///
/// Two pictures from one value, which is what keeps them honest: the
/// [`target`](Self::target) both lights up what would change and decides
/// whether the chip is drawn as a drop or as a refusal, so a mark cannot
/// promise something the release will not do. See [`crate::canvas::carry_target`].
pub struct CarryChrome<'a> {
    /// The name of what is being carried, as it is written on the chip.
    pub label: &'a str,
    /// What letting go here would do, in words
    /// ([`crate::canvas::carry_note`]). Empty draws as one line.
    pub note: &'a str,
    /// Where the pointer is.
    pub at: (f32, f32),
    pub target: crate::canvas::CarryTarget,
    /// What the chip has to stay inside — the window, or an editor window's
    /// own frame when the pointer is over one of those.
    pub bounds: Rect,
    /// Whether the chip sits above the pointer rather than under it: a file
    /// from the desktop comes with the desktop's own picture hanging below
    /// ([`crate::canvas::carry_chip_lifted`]).
    pub lifted: bool,
}

/// The channel rack's contents.
pub struct RackChrome<'a> {
    pub panel: PanelLayout,
    pub layout: RackLayout,
    pub channels: &'a [ChannelInfo],
    pub selected: usize,
    /// What the pointer is over. A row that lights up under the pointer is how
    /// a list says it is a list of things you can click.
    pub hover: Option<RackHit>,
    /// Every mixer strip's name, master last — what the route menu's rows say.
    pub route_names: &'a [String],
    /// How many strips there are, master included. The route chip's numbering
    /// needs it to tell "the master" from "the last track somebody made".
    pub strips: usize,
    /// The route menu, while it is open, and whose row opened it. Drawn last,
    /// over everything in the rack.
    pub route_menu: Option<&'a crate::canvas::RouteMenu>,
    pub route_menu_open: Option<usize>,
    /// Which row is having its name typed into, so a caret is drawn on it.
    ///
    /// A rename writes straight into the document and the row updates live,
    /// which is the right mechanism and gives no sign that the keyboard has
    /// been captured. The search box has had a caret since it was written and
    /// this is the same claim for a row's name.
    pub renaming: Option<usize>,
    /// The field's caret and selection, while a row is being renamed.
    pub rename: Option<RenameMarks>,
    /// Every strip's colour, in `route_names` order, master last — what a
    /// row's route chip is filled with.
    pub route_colors: &'a [[u8; 4]],
    /// The rows feeding the selected mixer strip, and its colour, while the
    /// mixer is showing (`docs/ux-routing-and-learning-plan.md` §3).
    pub glow: Option<([u8; 4], &'a [usize])>,
}

/// Where the caret and the selection of an inline rename are, in points
/// from the name's left — measured by the window, since `draw_window`
/// cannot shape. One value serves whichever panel is renaming, because only
/// one thing is ever being renamed.
///
/// > *"in the mixer track when typing its not showing selection highlights
/// > like when i do ctrl a for example"*
///
/// A rename used to draw one caret at the end of the name, whatever the
/// field's caret and selection actually were; this is the field's own truth,
/// drawn the way the name prompt draws it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenameMarks {
    pub caret_x: f32,
    pub selection: Option<(f32, f32)>,
    pub caret_on: bool,
}

/// The prefab list's contents (TDD §10.5).
pub struct PrefabChrome<'a> {
    pub panel: PanelLayout,
    pub layout: crate::canvas::PrefabLayout,
    pub prefabs: &'a [crate::document::PrefabInfo],
    /// What the pointer is over, so a row lights up.
    pub hover: Option<crate::canvas::PrefabHit>,
    /// Which row is having its name typed into, so a caret is drawn on it.
    pub renaming: Option<usize>,
    pub rename: Option<RenameMarks>,
}

/// The soundfont browser's contents (TDD §17.5).
pub struct BrowserChrome<'a> {
    pub panel: PanelLayout,
    pub layout: BrowserLayout,
    pub query: &'a str,
    pub files: &'a [LibraryEntry],
    pub presets: &'a [LibraryEntry],
    pub selected_file: Option<usize>,
    /// Which preset the selected channel is playing, so the browser can say
    /// which instrument is on it.
    pub selected_preset: Option<usize>,
    /// Which preset row has the **keyboard**, against `selected_preset`'s
    /// "which one is on the channel". Two different questions, so two marks:
    /// an outline for where the arrow keys are, a wash for what is playing.
    pub focus_preset: Option<usize>,
    /// The Import tab's row the arrows are on.
    pub focus_file: Option<usize>,
    /// Whether the search box has the keyboard, so the caret is drawn.
    pub searching: bool,
    /// The box as a field while it has the keyboard — caret and selection
    /// where they are, measured by the window. `None` draws the box plain.
    pub search_field: Option<TextFieldChrome>,
    /// What the pointer is over, so a button can light up.
    pub hover: Option<BrowserHit>,
    /// Which of the panel's lists is showing.
    pub mode: crate::canvas::BrowserMode,
    /// Which kind of file the Import tab is showing, so its two buttons can
    /// say which one is on.
    pub import_kind: fontelle_types::FolderKind,
    /// What control each settings row is drawn as, parallel to `files` in
    /// [`BrowserMode::Settings`](crate::canvas::BrowserMode::Settings) — a
    /// slider's groove, a switch's pill, a choice's caret. Empty in every other
    /// mode, so a soundfont row draws none.
    pub settings_controls: &'a [crate::canvas::SettingControl],
    /// Which settings row the arrow keys are on, so it wears the focus outline.
    pub focus_setting: Option<usize>,
}

/// The arrangement's contents. Read-only, like every other canvas here
/// (INVARIANT 2).
pub struct TimelineChrome<'a> {
    /// Vocal clips' stretches still being sung, in each clip's own ticks —
    /// drawn hatched on the block.
    pub vocal_spans: &'a [(fontelle_types::ClipId, Vec<(Tick, Tick)>)],
    pub panel: PanelLayout,
    pub layout: TimelineLayout,
    pub view: TimelineView,
    pub lanes: &'a [LaneInfo],
    pub clips: &'a [ClipInfo],
    pub selection: &'a [fontelle_types::ClipId],
    /// Where the playhead is in the *song*, and where the time marker is.
    pub playhead_tick: Tick,
    pub marker_tick: Tick,
    pub marquee: Option<Rect>,
    /// Whether the arrangement is the panel the keyboard is talking to, so
    /// Delete and Ctrl+D visibly belong to one canvas rather than to both.
    pub focused: bool,
    /// The controls across the top.
    pub toolbar: TimelineToolbar,
    /// Which tool is on, so its chip is lit.
    pub tool: crate::canvas::TimelineTool,
    /// Whether the Stretch switch is on, so its chip is lit — see
    /// `TimelineControl::Stretch`.
    pub stretch: bool,
    /// Which mode the Stretch chip is in — what it says.
    pub stretch_mode: fontelle_types::ClipStretch,
    /// Which one the pointer is over, so it lights before it is pressed.
    pub hover: Option<TimelineControl>,
    /// The block under the pointer and which part of it, so an audio block
    /// shows its fade handles before it is chosen and the handle under the
    /// pointer lights — FL shows its fade handles on the clip under the
    /// pointer, and a corner that looks like the rest of the caption is one
    /// nobody finds.
    pub hover_clip: Option<(fontelle_types::ClipId, crate::canvas::ClipPart)>,
    /// The fade being dragged right now, so the block can say how long it
    /// is while it is being set.
    pub fading: Option<(fontelle_types::ClipId, crate::canvas::FadeEnd)>,
    /// Whether there is anything on the clip clipboard, so Paste can say
    /// whether pressing it would do anything.
    pub can_paste: bool,
    /// The cut tool's stroke, while it is being drawn. The same thing the
    /// roll's has, and for the same reason: a tool whose gesture leaves no
    /// mark is one you have to aim blind.
    pub slice: Option<((f32, f32), (f32, f32))>,
    /// The edge a snap-off drag has landed on because it came near it —
    /// drawn as a guide down the grid, so the pull is seen and not only felt.
    /// See `canvas::MAGNET_PX`.
    pub magnet: Option<Tick>,
    /// Which lane header is having its name typed into. See
    /// [`RackChrome::renaming`].
    pub renaming: Option<usize>,
    pub rename: Option<RenameMarks>,
    /// The selected points of an automation block, and whose they are, so
    /// they are drawn lit. See `Timeline::point_selection`.
    pub point_clip: Option<fontelle_types::ClipId>,
    pub point_selection: &'a [fontelle_types::PointId],
    /// The time selection, in song ticks — the loop, or the one being
    /// dragged out on the ruler right now. Drawn on the ruler and as a band
    /// down the grid, so what will loop is visible where it is edited.
    pub loop_range: Option<(Tick, Tick)>,
    /// The take being recorded, in song ticks, while one is being recorded.
    ///
    /// > *"i cannot see the clip being made as im recording please add that so
    /// > i can see the clip being recorded in the arrangement as im
    /// > recording."*
    ///
    /// Not a clip: it is not in the document and will not be until the
    /// transport stops, so it is drawn as a band rather than as a block, at
    /// the bottom of the grid where `AddAudioClip` will put the row it makes.
    /// Drawing it as an ordinary clip would be a picture of a document that
    /// does not exist yet.
    pub recording: Option<(Tick, Tick)>,
    /// The notes of a take being recorded into the **open** clip, in that
    /// clip's ticks, drawn into its block as it is played. The note-take
    /// counterpart of [`recording`](Self::recording): not in the document
    /// until the transport stops, and drawn in the record colour so they
    /// cannot be mistaken for notes that are.
    pub take_notes: &'a [crate::document::NotePreview],
    /// The clips feeding the selected mixer strip, and its colour, while the
    /// mixer is showing (`docs/ux-routing-and-learning-plan.md` §3). The
    /// others are drawn dimmed; these as they always are.
    pub glow: Option<([u8; 4], &'a [fontelle_types::ClipId])>,
    /// The row a click on its header selected, lit — where new material with
    /// no row of its own lands (`docs/ux-routing-and-learning-plan.md` §2).
    pub selected_lane: Option<usize>,
    /// The song's meter: where the bars fall (`canvas::timeline_grid_lines`).
    pub meter: &'a fontelle_types::Meter,
    /// The change chosen on the ruler, which the signature box edits.
    pub meter_selected: Option<u32>,
    /// While a flag is dragged: the bar it would land on.
    pub meter_moving: Option<u32>,
    /// Where the key changes (board report #59), each a flag on the ruler.
    pub key_changes: &'a [fontelle_types::KeyChange],
    /// The key change chosen on the ruler, which the roll's key boxes edit.
    pub key_selected: Option<u32>,
    /// The rest of a shift- or ctrl-clicked set of rows, lit the same.
    pub also_selected: &'a [usize],
    /// How strongly to draw the ghost of a first clip, 0..1, while the
    /// arrangement has none — `canvas::ghost_pulse`'s breath. `None` draws
    /// no ghost; and with any clip there is none to draw whatever this says.
    pub ghost: Option<f32>,
    /// Each clip's name as it fits its block (`canvas::clip_caption`),
    /// drawn in the middle of its caption band. A clip with none here
    /// shows its whole name when it fits, and nothing when it does not.
    pub captions: &'a std::collections::HashMap<fontelle_types::ClipId, String>,
}

/// Everything the piano roll draws from. All of it is read-only: the roll is a
/// view and never a mutator (INVARIANT 2).
pub struct RollChrome<'a> {
    /// Whether the roll is the canvas the keyboard is talking to.
    ///
    /// The arrangement has said so since it was written; the roll had no way
    /// to, so half the answer was missing and *"you don't accidentally do
    /// something in the wrong window"* only worked in one direction.
    pub focused: bool,
    pub layout: RollLayout,
    pub toolbar: ToolbarLayout,
    pub view: RollView,
    pub notes: &'a Arena<NoteId, Note>,
    pub selection: &'a [NoteId],
    /// Where the playhead is *within the clip*, or `None` when the transport
    /// is somewhere this clip does not cover.
    pub playhead_tick: Option<Tick>,
    /// The song's meter as the open clip sees it: the bars, beats and every
    /// finer line are where it puts them.
    pub meter: &'a crate::canvas::MeterView,
    /// What the mouse is doing, so the toolbar can light the tool that is on.
    pub tool: Tool,
    pub snap: SnapDivision,
    /// Which note property the lane under the grid is showing.
    pub lane_property: LaneProperty,
    /// Which keys the instrument on the channel can actually play, and what
    /// each one is called. `KeyMap::unknown` greys nothing — see
    /// [`crate::document::KeyMap`].
    pub key_map: &'a crate::document::KeyMap,
    /// Other instruments' notes, drawn behind these ones.
    pub ghosts: &'a [GhostNote],
    /// Which filter the chip is on, so it can say so and light up.
    pub ghost_filter: GhostFilter,
    /// What the chip says — the filter with the instrument's name
    /// (`GhostFilter::caption`). Empty draws the filter's short label.
    pub ghost_caption: String,
    /// The notes of the take being recorded, so far, drawn over the clip's
    /// own in the record colour — see [`TimelineChrome::take_notes`] and
    /// `DocumentHost::recording_notes`.
    pub recording: &'a [crate::document::NotePreview],
    /// The time selection, in **this clip's** ticks, or `None`. Drawn on the
    /// ruler and as a band down the grid, like the arrangement's.
    pub loop_range: Option<(Tick, Tick)>,
    /// Where the **time marker** is within this clip, or `None` when it is
    /// somewhere the clip does not cover. Play starts here.
    pub marker_tick: Option<Tick>,
    /// The selection box being dragged, if one is.
    pub marquee: Option<Rect>,
    pub hover: Option<RollControl>,
    /// The lane chip's menu, while it is open. Drawn last, over everything.
    pub lane_menu: Option<&'a crate::canvas::LaneMenu>,
    /// The Tools panel, while it is open. Drawn last, like the menu.
    pub tools_panel: Option<&'a crate::canvas::ToolsDialog>,
    /// Whether the roll follows the playhead: the follow chip is lit.
    pub follow: bool,
    /// What the Tools panel is set to, which is where its rows read their
    /// names and values from.
    pub tools: &'a crate::canvas::Tools,
    /// How long the clip being edited is, in its own ticks, or `None` for a
    /// host with no clip. The grid past it is shaded: a note written there
    /// does not sound, because a clip's length is the window on its content
    /// (TDD §11.4), and a silent note with nothing to show for it is a bug
    /// report waiting to happen.
    pub clip_length: Option<Tick>,
    /// The cut tool's line while it is being drawn, in screen points.
    pub slice: Option<((f32, f32), (f32, f32))>,
    /// Whether the strip down the side is a keyboard or a list of names.
    pub key_style: crate::canvas::KeyStyle,
    /// Which keys a MIDI keyboard is holding down right now, one bit each —
    /// lit on the keyboard down the side so a phrase can be played and then
    /// written in. Zero when nothing is plugged in, which draws the keyboard
    /// exactly as it always was. See `fontelle_midi::LiveKeys`.
    pub live_keys: u128,
    /// The song's key as the roll uses it — `None` with no key, and on a
    /// kit, whose rows are drums. See `canvas::row_shade`.
    pub scale: Option<crate::canvas::RollScale>,
    /// Where the key changes inside the clip, in its own ticks: each
    /// stretch's rows are shaded by its own key (#59). Empty for one key.
    pub scale_spans: &'a [(Tick, Option<crate::canvas::RollScale>)],
    /// The song's key as the chips say it, and the root the root chip shows
    /// (the one a scale will be built on when none is chosen yet).
    pub key: Option<&'a fontelle_types::KeyScale>,
    pub key_root: u8,
    /// A vocal track's layer — its words, phrases and sung pitch — when the
    /// roll is showing one.
    pub vocal: Option<vocal::RollVocal<'a>>,
    /// Smart chords: the two switches and the strip on a placed note.
    pub chords: RollChords,
}

/// The roll's smart chords, as drawn (phase 3).
#[derive(Debug, Clone, Default)]
pub struct RollChords {
    /// The Chords chip is lit.
    pub smart: bool,
    /// The In key chip is lit.
    pub locked: bool,
    pub strip: Option<ChordStripChrome>,
    /// The chord under the pointer, as notes ghosted where it would go.
    pub ghosts: Vec<GhostNote>,
    /// *Find my scale…*'s candidate under the pointer: the notes outside
    /// these pitch classes are outlined.
    pub outline_outside: Option<u16>,
    /// What is left of notes just deleted (`canvas::Particles`).
    pub flecks: Vec<crate::canvas::Fleck>,
    /// An open tool's notes as it would leave them — the ones it rewrites
    /// and the ones it adds — for the property lane to show their values.
    pub previews: Vec<fontelle_model::Note>,
    /// The notes an open tool changes or removes, drawn dimmed under its
    /// ghosts.
    pub dimmed: Vec<fontelle_types::NoteId>,
}

/// The strip open on a placed note.
#[derive(Debug, Clone)]
pub struct ChordStripChrome {
    pub layout: crate::canvas::ChordStripLayout,
    /// Each chip's name and small line (`canvas::chord_chip_caption`).
    pub captions: Vec<(String, String)>,
    pub hover: Option<usize>,
    pub suggest: fontelle_types::chord::Suggest,
    pub extension: fontelle_types::chord::Extension,
    pub voicing: fontelle_types::chord::Voicing,
    pub inversion: fontelle_types::chord::Inversion,
}

/// The instrument editor's contents (TDD §7.2).
pub struct InstrumentChrome<'a> {
    pub layout: InstrumentLayout,
    pub view: &'a InstrumentView,
    /// Which control the pointer is over, so a knob lights up before it is
    /// grabbed.
    pub hover: Option<(usize, usize)>,
    /// Which control is being dragged.
    pub active: Option<(usize, usize)>,
    /// Which preset chip the pointer is over, so it lights before it is
    /// clicked. Its own field rather than a value of `hover`, because a chip
    /// is not a control — see `instrument_preset_hit`.
    pub hover_preset: Option<usize>,
    /// The same, for the key row.
    pub hover_key: Option<usize>,
    /// A Master's monitor deck, and where its parts go.
    pub meter: Option<MasterChrome>,
}

/// A Master's window's own parts (`canvas::master_meter`).
#[derive(Debug, Clone, PartialEq)]
pub struct MasterChrome {
    pub deck: crate::canvas::MasterDeckLayout,
    pub view: crate::canvas::MasterMeterView,
    /// The short-term and momentary lines, already across the graph.
    pub trace: Vec<(f32, f32)>,
    pub momentary: Vec<(f32, f32)>,
    pub hover_measure: bool,
}

/// The mixer panel's contents (TDD §13).
pub struct MixerChrome<'a> {
    pub layout: crate::canvas::MixerLayout,
    pub strips: &'a [crate::document::MixerStrip],
    /// The peak each strip has hit since the last frame, per channel, in the
    /// same order as `strips`. Shorter is read as silence, so a frame taken
    /// while the graph is being replaced draws quiet meters rather than
    /// panicking.
    pub peaks: &'a [[f32; 2]],
    /// What the pointer is over, so a control lights up before it is grabbed.
    pub hover: Option<crate::canvas::MixerHit>,
    /// And what is being dragged, which is also what makes the read-out under
    /// a strip show its **pan** while the pan is the thing moving.
    pub active: Option<crate::canvas::MixerHit>,
    /// Which strip the options column is about, drawn with a ring so the
    /// column and the strip it describes are visibly one thing.
    pub selected: usize,
    /// The strip whose name is being typed over, if one is — drawn with a
    /// caret, the same as the rack's rows and the arrangement's lanes.
    pub renaming: Option<usize>,
    pub rename: Option<RenameMarks>,
    /// What the options column's output row says — worked out where the route
    /// names are, rather than in the drawing code.
    pub output_label: String,
    /// And what its **input** row says (TDD §15.4): the device this track
    /// records from, or that it records nothing.
    pub input_label: String,
    /// Whether that input is heard (the Monitor switch, lit when on).
    pub monitoring: bool,
    /// An insert being dragged up or down the chain: the slot it started in
    /// and the slot it is over.
    pub insert_drag: Option<(usize, usize)>,
    /// A strip being carried along the row, `(from, to)`, once it has
    /// travelled — the carried strip dimmed and an accent bar where it lands.
    pub moving_strip: Option<(usize, usize)>,
    /// The output row's menu, while it is open, and the names its rows read.
    pub output_menu: Option<&'a crate::canvas::RouteMenu>,
    /// The send menu, likewise — a separate field because the two are over the
    /// same list and mean different things, and only one is ever open.
    pub send_menu: Option<&'a crate::canvas::RouteMenu>,
    pub route_names: &'a [String],
    /// Where the selected track's output goes, as an index into
    /// `route_names` — so the menu can say where you are as well as where you
    /// could go.
    pub output: Option<usize>,
    /// The patch cables as they hang this frame (`crate::cables`), drawn in
    /// the layout's patch bay.
    pub cables: &'a [crate::cables::CableLine<fontelle_types::MixerTrackId>],
    /// The send whose knob is under the pointer or being turned.
    pub cable_hot: Option<crate::cables::CableKey<fontelle_types::MixerTrackId>>,
    /// A cable's plug is in the hand: the cables are drawn over the whole
    /// mixer rather than clipped to the bay, so it can be carried up to a
    /// strip.
    pub carrying_cable: bool,
    /// The bay's handle is under the pointer or being dragged.
    pub seam_hot: bool,
    /// What feeds each strip, as the caption under its name, in `strips`
    /// order (`canvas::fed_by_caption`). Shorter is read as nothing.
    pub fed_by: &'a [String],
    /// The strip the pointer is naming from elsewhere — a rack row's route
    /// chip, an audio block — outlined in its colour so where it goes is seen
    /// from both ends.
    pub strip_glow: Option<usize>,
}

/// One EQ, as the editor draws it.
pub struct EffectChrome {
    pub layout: crate::canvas::EqLayout,
    pub config: fontelle_types::EqConfig,
    /// The analyser behind the curve, as an outline — see
    /// [`crate::canvas::spectrum_points`]. Empty draws nothing at all, which
    /// is what a stopped transport gets.
    pub spectrum: Vec<(f32, f32)>,
    /// The curve, already turned into points — computed once with the rest of
    /// the frame's arithmetic rather than inside the drawing code.
    pub curve: Vec<(f32, f32)>,
    /// The selected band's own response, drawn faintly behind the sum so the
    /// band in hand can be seen against the shape it is part of.
    pub band_curve: Vec<(f32, f32)>,
    /// Which band the pointer is over, and which one it has hold of.
    pub hover: Option<usize>,
    pub active: Option<usize>,
    /// Which control under the curve the pointer is over.
    pub hover_field: Option<crate::canvas::EqField>,
    /// What the panel says this insert is: the strip's name and the effect's.
    pub title: String,
    pub bypassed: bool,
}

pub struct TransportChrome<'a> {
    pub layout: TransportBarLayout,
    pub view: TransportView,
    pub meters: [Meter; 2],
    /// The position read-out, already shaped.
    pub readout: &'a TextLayout,
    /// The tempo box's number, already shaped. Its own field rather than a
    /// `Labels` lookup for the same reason `readout` is: it changes every time
    /// it is dragged, and caching a string that never repeats is a leak.
    pub tempo: &'a TextLayout,
    /// The time signature, likewise.
    pub signature: &'a TextLayout,
    /// "Song" or "Clip" — see [`PlayMode`](crate::document::PlayMode).
    pub mode: &'a TextLayout,
    /// What the pointer is over, so the control under it can light up.
    pub hover: Option<TransportHit>,
    /// The **time marker**: where play starts and where a stop comes back to.
    pub marker_sample: i64,
    /// Whether the transport is in clip mode, so the chip can be lit.
    pub clip_mode: bool,
    /// The tempo box while it is being **typed into**: the field replaces
    /// the number. `None` — nearly always — draws the number.
    pub tempo_field: Option<TextFieldChrome>,
}

/// Builds the whole window picture.
///
/// Everything the window looks like is decided here, from data. That is what
/// makes "the theme is ignored" and "the panel is in the wrong place" testable
/// failures rather than things somebody has to notice.
/// The frame as a surface takes it: `scene`, drawn in **logical points**,
/// scaled up to the surface's **physical pixels** by the display's `scale`.
///
/// Every layout in the window is in points — the size it is laid out at is
/// the surface's pixels over the scale, and the pointer is divided by the
/// same scale — while the renderer draws one scene unit to one pixel. This
/// is where the two meet. Without it a 150 % display (Windows' default on
/// most laptops) drew the window into the top-left two thirds of itself and
/// every click landed on what was drawn half as far again from the corner:
/// *"it's like it's squishing everything into the top corner and squishing
/// my mouse offset in that direction too."*
///
/// At 1:1, or handed a scale that is not a scale, the scene goes through as
/// it is and nothing is copied; otherwise it is appended to `frame` under the
/// one transform, and `frame` is what to render.
pub fn for_surface<'a>(scene: &'a Scene, scale: f64, frame: &'a mut Scene) -> &'a Scene {
    if !scale.is_finite() || scale <= 0.0 || (scale - 1.0).abs() < 1e-9 {
        return scene;
    }
    frame.reset();
    frame.append(scene, Some(Affine::scale(scale)));
    frame
}

pub fn draw_window(scene: &mut Scene, theme: &Theme, layout: &WindowLayout, chrome: &Chrome<'_>) {
    scene.reset();

    let p = &theme.palette;
    let m = &theme.metrics;

    // The ground. Also painted by `RenderParams::base_color`, but painting it
    // here too is what keeps this function the whole picture — a partial
    // redraw clips to a dirty region and never gets a fresh base.
    // Solid, whatever the theme says: every partial redraw starts from it,
    // and a see-through ground would pile up frame on frame.
    fill_rect(
        scene,
        layout.window,
        Color([p.window.0[0], p.window.0[1], p.window.0[2], 0xff]),
    );
    draw_backdrop(
        scene,
        layout.window,
        backdrop_for(
            &chrome.backdrops,
            crate::theme::BackdropPanel::Window,
            layout.window,
        ),
    );

    // The start menu is the whole picture while it is up. Not an overlay on
    // a dimmed studio: a launch shows a menu, and the studio appears when
    // something on it is chosen.
    if let Some(welcome) = &chrome.welcome {
        draw_welcome(scene, theme, chrome.labels, welcome);
        // The settings page, opened from the card's gear — under the menu,
        // because its drop-downs are menus.
        if let Some(page) = &chrome.settings_page {
            faded(scene, layout.window, chrome.appear.page, |scene| {
                draw_settings_page(scene, theme, chrome.labels, layout.window, page)
            });
        }
        // The one thing above it: the name prompt *New project* opens.
        faded(scene, layout.window, chrome.appear.menu, |scene| {
            draw_context_menu(
                scene,
                theme,
                chrome.labels,
                chrome.menu,
                chrome.field.as_ref(),
            )
        });
        if let Some(help) = &chrome.help {
            faded(scene, layout.window, chrome.appear.page, |scene| {
                draw_help(scene, theme, chrome.labels, layout.window, help)
            });
        }
        if let Some(keybinds) = &chrome.keybinds {
            faded(scene, layout.window, chrome.appear.page, |scene| {
                draw_keybinds(scene, theme, chrome.labels, layout.window, keybinds)
            });
        }
        return;
    }

    draw_transport_bar(
        scene,
        theme,
        chrome.labels,
        &chrome.transport,
        backdrop_for(
            &chrome.backdrops,
            crate::theme::BackdropPanel::Transport,
            layout.window,
        ),
    );

    if let Some(rack) = &chrome.rack {
        draw_panel_frame_with(
            scene,
            theme,
            &rack.panel,
            backdrop_for(
                &chrome.backdrops,
                crate::theme::BackdropPanel::Channels,
                layout.window,
            ),
        );
        draw_label(
            scene,
            chrome.labels,
            "Channels",
            rack.panel.header,
            m,
            p.text,
        );
        draw_rack(scene, theme, chrome.labels, rack);
    }
    if let Some(prefabs) = &chrome.prefabs {
        draw_panel_frame_with(
            scene,
            theme,
            &prefabs.panel,
            backdrop_for(
                &chrome.backdrops,
                crate::theme::BackdropPanel::Channels,
                layout.window,
            ),
        );
        draw_label(
            scene,
            chrome.labels,
            "Prefabs",
            prefabs.panel.header,
            m,
            p.text,
        );
        draw_prefabs(scene, theme, chrome.labels, prefabs);
    }
    if let Some(browser) = &chrome.browser {
        draw_panel_frame_with(
            scene,
            theme,
            &browser.panel,
            backdrop_for(
                &chrome.backdrops,
                crate::theme::BackdropPanel::Browser,
                layout.window,
            ),
        );
        draw_label(
            scene,
            chrome.labels,
            chrome.browser_title,
            browser.panel.header,
            m,
            p.text,
        );
        draw_browser(scene, theme, chrome.labels, browser, chrome.status);
    }

    if let Some(timeline) = &chrome.timeline {
        draw_panel_frame(scene, theme, &timeline.panel);
        draw_label(
            scene,
            chrome.labels,
            ARRANGEMENT,
            timeline.panel.header,
            m,
            p.text,
        );
        draw_timeline(
            scene,
            theme,
            chrome.labels,
            timeline,
            backdrop_for(
                &chrome.backdrops,
                crate::theme::BackdropPanel::Arrangement,
                layout.window,
            ),
        );
    }
    // The seam between the arrangement and the editor, drawn as a grip so it
    // is visibly a thing you can drag.
    for seam in [layout.divider, layout.sidebar_split] {
        if seam.is_empty() {
            continue;
        }
        let width = (seam.width * 0.06).clamp(20.0, 72.0).min(seam.width);
        fill_rect_rounded(
            scene,
            Rect::new(
                seam.x + (seam.width - width) / 2.0,
                seam.y + (seam.height - 2.0).max(0.0) / 2.0,
                width,
                2.0,
            ),
            1.0,
            p.border,
        );
    }
    // The sidebar's own seam runs the other way, so its grip does too.
    if !layout.sidebar_seam.is_empty() {
        let seam = layout.sidebar_seam;
        let height = (seam.height * 0.06).clamp(20.0, 72.0).min(seam.height);
        fill_rect_rounded(
            scene,
            Rect::new(
                seam.x + (seam.width - 2.0).max(0.0) / 2.0,
                seam.y + (seam.height - height) / 2.0,
                2.0,
                height,
            ),
            1.0,
            p.border,
        );
    }

    if layout.panel.frame.is_empty() {
        return;
    }

    let frame = rounded(layout.panel.frame, m.corner_radius);
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        p.panel.to_peniko(),
        None,
        &frame,
    );

    // The header rounds at the top only. Drawing it as a plain rectangle would
    // square off the panel's top corners; drawing it fully rounded would round
    // its bottom two into the body it sits against.
    if !layout.panel.header.is_empty() {
        let h = layout.panel.header;
        scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            p.panel_header.to_peniko(),
            None,
            &RoundedRect::from_rect(
                KRect::new(h.x as f64, h.y as f64, h.right() as f64, h.bottom() as f64),
                RoundedRectRadii::new(m.corner_radius as f64, m.corner_radius as f64, 0.0, 0.0),
            ),
        );
    }

    if m.border_width > 0.0 {
        scene.stroke(
            &Stroke::new(m.border_width as f64),
            Affine::IDENTITY,
            p.border.to_peniko(),
            None,
            &frame,
        );
    }

    match chrome.tab {
        EditorTab::Roll => {
            if let Some(roll) = &chrome.roll {
                draw_piano_roll(
                    scene,
                    theme,
                    chrome.labels,
                    roll,
                    backdrop_for(
                        &chrome.backdrops,
                        crate::theme::BackdropPanel::Roll,
                        layout.window,
                    ),
                );
            }
        }
        EditorTab::Mixer => {
            if let Some(mixer) = &chrome.mixer {
                draw_backdrop(
                    scene,
                    mixer.layout.body,
                    backdrop_for(
                        &chrome.backdrops,
                        crate::theme::BackdropPanel::Mixer,
                        layout.window,
                    ),
                );
                draw_mixer(scene, theme, chrome.labels, mixer);
            }
        }
    }
    draw_editor_tabs(scene, theme, chrome);
    // Everybody else in the session, over the canvases they point at and
    // under every page, menu and card.
    people::draw_people(
        scene,
        theme,
        chrome.labels,
        chrome.people,
        chrome.timeline.as_ref().map(|t| &t.layout),
    );

    draw_text(
        scene,
        chrome.panel_title,
        layout.panel.header.x + m.panel_padding,
        // Vertically centred in the header by its own measured height, so a
        // theme with a bigger font stays centred without a second number to
        // keep in sync.
        layout.panel.header.y + (layout.panel.header.height - chrome.panel_title.height) / 2.0,
        p.text,
    );

    // Absolutely last: a tip is above everything, including an open menu —
    // which is the one place in this window where a control's meaning is least
    // obvious and its explanation most wanted.
    // Over everything else in the window, including the transport bar: a menu
    // drawn under the thing it was opened from is a menu you cannot read.
    // The settings page goes under it: its drop-downs and its name prompt
    // are menus, and they open over the page.
    if let Some(page) = &chrome.settings_page {
        faded(scene, layout.window, chrome.appear.page, |scene| {
            draw_settings_page(scene, theme, chrome.labels, layout.window, page)
        });
    }
    if let Some(tour) = &chrome.tour {
        draw_tour(scene, theme, chrome.labels, layout.window, tour);
    }
    // The Voicebanks page and the singer picker, over the studio (with or
    // without a vocal track in the roll) and under their terms menus.
    if let Some(overlay) = &chrome.vocal_overlay {
        vocal::draw_vocal_overlays(scene, theme, chrome.labels, overlay);
    }
    faded(scene, layout.window, chrome.appear.menu, |scene| {
        draw_context_menu(
            scene,
            theme,
            chrome.labels,
            chrome.menu,
            chrome.field.as_ref(),
        )
    });
    draw_tooltip(scene, theme, chrome);
    // Last of all: what the pointer is holding.
    if let Some(carry) = &chrome.carry {
        draw_carry(scene, theme, chrome.labels, carry);
    }
    // Over even that: the transient banner, and — above everything — the modal.
    if let Some((text, undoable)) = chrome.toast {
        faded(scene, layout.window, chrome.appear.toast, |scene| {
            draw_toast(scene, theme, chrome.labels, layout.window, text, undoable)
        });
    }
    if let Some((label, fraction)) = chrome.notices.job {
        draw_job_card(scene, theme, chrome.labels, layout.window, label, fraction);
    }
    if let Some(flash) = chrome.notices.saved {
        draw_saved_flash(scene, theme, chrome.labels, flash);
    }
    if let Some((question, button, cancel)) = chrome.confirm {
        draw_confirm(
            scene,
            theme,
            chrome.labels,
            layout.window,
            question,
            button,
            cancel,
        );
    }
    if let Some(colour) = chrome.notices.sharing {
        let dot = crate::canvas::share_dot(chrome.transport.layout.share);
        if !dot.is_empty() {
            let [r, g, b, a] = crate::canvas::peer_colour(colour);
            fill_rect_rounded(scene, dot, dot.width / 2.0, Color::rgba(r, g, b, a));
        }
        // Something said and not yet read: the same dot at the other corner,
        // in the accent.
        if chrome.notices.chat_unread && !dot.is_empty() {
            let share = chrome.transport.layout.share;
            let unread = Rect::new(
                share.x + (share.right() - dot.right()),
                dot.y,
                dot.width,
                dot.height,
            );
            fill_rect_rounded(scene, unread, unread.width / 2.0, theme.palette.accent);
            stroke_rect_rounded(scene, unread, unread.width / 2.0, 1.0, theme.palette.window);
        }
    }
    if let Some(share) = &chrome.notices.share {
        draw_share_panel(
            scene,
            theme,
            chrome.labels,
            layout.window,
            chrome.transport.layout.share,
            share,
        );
    }
    if let Some((editor, caret_on)) = chrome.notices.theme_editor {
        theme_editor::draw_theme_editor(scene, theme, chrome.labels, editor, caret_on);
    }
    if let Some(question) = chrome.notices.save_prompt {
        draw_save_prompt(scene, theme, chrome.labels, layout.window, question);
    }
    if let Some(question) = &chrome.notices.question {
        draw_question(scene, theme, chrome.labels, layout.window, question);
    }
    // And the shortcuts sheet, which is a page rather than a prompt: over
    // the studio and its menus, under nothing. The guide is the same.
    if let Some(help) = &chrome.help {
        faded(scene, layout.window, chrome.appear.page, |scene| {
            draw_help(scene, theme, chrome.labels, layout.window, help)
        });
    }
    if let Some(keybinds) = &chrome.keybinds {
        faded(scene, layout.window, chrome.appear.page, |scene| {
            draw_keybinds(scene, theme, chrome.labels, layout.window, keybinds)
        });
    }
}

/// A mute or solo switch as an icon: muted ink when off (plain ink under the
/// pointer), its own colour on a soft wash of it when on. No box when off —
/// a box is what made every switch read as a lettered button.
fn draw_switch_icon(
    scene: &mut Scene,
    p: &crate::theme::Palette,
    rect: Rect,
    icon: crate::icon::Icon,
    on: bool,
    colour: Color,
    lit: bool,
) {
    if rect.is_empty() {
        return;
    }
    if on {
        fill_rect_rounded(scene, rect.inset(-1.0), 3.0, colour.with_alpha(0x40));
    }
    let side = rect.width.min(rect.height);
    let glyph = Rect::new(
        rect.x + (rect.width - side) / 2.0,
        rect.y + (rect.height - side) / 2.0,
        side,
        side,
    )
    .inset(1.0);
    let ink = if on {
        colour
    } else if lit {
        p.text
    } else {
        p.text_muted
    };
    draw_icon(scene, icon, glyph, ink);
}

/// The guide page (`canvas::guide`): a scrim, a card, the sections down its
/// left and the chosen one's pages on the right, as reading.
fn draw_help(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    window: Rect,
    chrome: &HelpChrome<'_>,
) {
    use crate::canvas::{GUIDE, GuideKind, HELP_CLOSE, HELP_SHORTCUTS, HELP_TITLE, HelpHit};
    // Drawn over other content: solid grounds (`Palette::solid`).
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    fill_rect(scene, window, p.window.with_alpha(200));
    let heights: Vec<Vec<f32>> = chrome
        .paragraphs
        .iter()
        .map(|page| page.iter().map(|t| t.height).collect())
        .collect();
    let l = crate::canvas::help_layout(window, m, chrome.section, &heights, chrome.scroll);
    if l.frame.is_empty() {
        return;
    }
    let radius = m.corner_radius * 2.0;
    fill_rect_rounded(scene, l.frame, radius, p.panel);
    stroke_rect_rounded(scene, l.frame, radius, 1.0, p.border);
    let centred_y = |r: Rect, h: f32| r.y + (r.height - h) / 2.0;
    if let Some(text) = labels.get(HELP_TITLE) {
        draw_text_clipped(
            scene,
            text,
            l.title,
            l.title.x,
            centred_y(l.title, text.height),
            p.text,
        );
    }
    if !l.close.is_empty() {
        let lit = chrome.hover == Some(HelpHit::Close);
        fill_rect_rounded(
            scene,
            l.close,
            m.corner_radius,
            if lit {
                p.accent.with_alpha(0x50)
            } else {
                p.panel_header
            },
        );
        stroke_rect_rounded(
            scene,
            l.close,
            m.corner_radius,
            m.border_width,
            if lit { p.accent } else { p.border },
        );
        if let Some(text) = labels.get(HELP_CLOSE) {
            draw_text_clipped(
                scene,
                text,
                l.close,
                l.close.x + (l.close.width - text.width) / 2.0,
                centred_y(l.close, text.height),
                p.text,
            );
        }
    }
    // The list: chosen lit with its bar, hovered on a plate. The "Coming
    // from" sections are set apart by a rule above the first of them.
    let first_coming = GUIDE.iter().position(|s| s.kind == GuideKind::ComingFrom);
    for (at, entry) in l.nav.iter().enumerate() {
        let chosen = at == l.section;
        let lit = chrome.hover == Some(HelpHit::Section(at));
        let plate = entry.inset(2.0);
        if Some(at) == first_coming {
            fill_rect(
                scene,
                Rect::new(entry.x + 8.0, entry.y, entry.width - 16.0, 1.0),
                p.grid_line,
            );
        }
        if chosen {
            fill_rect_rounded(scene, plate, m.corner_radius, p.accent.with_alpha(0x30));
            fill_rect_rounded(
                scene,
                Rect::new(plate.x, plate.y + 4.0, 3.0, (plate.height - 8.0).max(0.0)),
                1.5,
                p.accent,
            );
        } else if lit {
            fill_rect_rounded(scene, plate, m.corner_radius, p.panel_header);
        }
        if let Some(text) = GUIDE.get(at).and_then(|s| labels.get(s.title)) {
            draw_text_clipped(
                scene,
                text,
                plate,
                plate.x + 12.0,
                centred_y(plate, text.height),
                if chosen || lit { p.text } else { p.text_muted },
            );
        }
    }
    if !l.shortcuts.is_empty() {
        let plate = l.shortcuts.inset(2.0);
        let lit = chrome.hover == Some(HelpHit::Shortcuts);
        fill_rect_rounded(
            scene,
            plate,
            m.corner_radius,
            if lit {
                p.accent.with_alpha(0x48)
            } else {
                p.panel_header
            },
        );
        stroke_rect_rounded(
            scene,
            plate,
            m.corner_radius,
            1.0,
            if lit { p.accent } else { p.border },
        );
        if let Some(text) = labels.get(HELP_SHORTCUTS) {
            draw_text_clipped(
                scene,
                text,
                plate,
                plate.x + 12.0,
                centred_y(plate, text.height),
                p.text,
            );
        }
    }
    // The ways out (hub card 0427): links as the start menu's footer draws
    // them, each with the mark that says it leaves the app.
    for ((link, cell), (_, caption)) in l.links.iter().zip(crate::canvas::HELP_LINKS) {
        if cell.is_empty() {
            continue;
        }
        let Some(text) = labels.get(caption) else {
            continue;
        };
        let ink = if chrome.hover == Some(HelpHit::Link(*link)) {
            p.text
        } else {
            p.accent
        };
        let mark = OUTWARD_MARK;
        let x = (cell.right() - mark - 5.0 - text.width).max(cell.x);
        let y = centred_y(*cell, text.height);
        draw_text_clipped(scene, text, *cell, x, y, ink);
        fill_rect(
            scene,
            Rect::new(x, y + text.height - 1.0, text.width.min(cell.width), 1.0),
            ink,
        );
        draw_outward_mark(
            scene,
            Rect::new(
                cell.right() - mark,
                centred_y(*cell, mark) - 1.0,
                mark,
                mark,
            ),
            ink,
        );
    }
    if !l.body.is_empty() && !l.nav.is_empty() {
        fill_rect(
            scene,
            Rect::new((l.body.x - 12.0).round(), l.body.y, 1.0, l.body.height),
            p.grid_line,
        );
    }
    if l.body.is_empty() {
        return;
    }
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            l.body.x as f64,
            l.body.y as f64,
            l.body.right() as f64,
            l.body.bottom() as f64,
        ),
    );
    let section = GUIDE.get(l.section);
    for block in &l.blocks {
        if block.media {
            let image = section
                .and_then(|s| s.pages.get(block.page))
                .and_then(|page| page.media)
                .and_then(|media| chrome.media.iter().find(|(m, _)| *m == media))
                .map(|(_, image)| image);
            draw_guide_clip(scene, block.rect, image, p);
            continue;
        }
        match block.paragraph {
            None => {
                let Some(page) = section.and_then(|s| s.pages.get(block.page)) else {
                    continue;
                };
                if let Some(text) = labels.get(page.title) {
                    draw_text_clipped(
                        scene,
                        text,
                        block.rect,
                        block.rect.x,
                        centred_y(block.rect, text.height),
                        p.accent,
                    );
                }
            }
            Some(at) => {
                if let Some(text) = chrome
                    .paragraphs
                    .get(block.page)
                    .and_then(|page| page.get(at))
                {
                    draw_text_clipped(scene, text, block.rect, block.rect.x, block.rect.y, p.text);
                }
            }
        }
    }
    scene.pop_layer();
}

/// The tour: the window dimmed round a ring on what the step is about, and
/// the card beside it — the title, the words, the step's choice if it has
/// one, and Back and Next.
fn draw_tour(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    window: Rect,
    chrome: &TourChrome<'_>,
) {
    use crate::canvas::{GUIDE, HELP_CLOSE, TOUR_BACK, TOUR_DONE, TOUR_NEXT, TourHit};
    // Drawn over other content: solid grounds (`Palette::solid`).
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    let steps = crate::canvas::tour_steps();
    let Some(&(section, page)) = steps.get(chrome.step) else {
        return;
    };
    let Some(page) = GUIDE.get(section).and_then(|s| s.pages.get(page)) else {
        return;
    };
    let body_height: f32 = chrome.paragraphs.iter().map(|t| t.height + 6.0).sum();
    let l = crate::canvas::tour_layout(
        window,
        m,
        chrome.target,
        body_height,
        chrome.choices.len(),
        chrome.step == 0,
        chrome.step + 1 == steps.len(),
        page.media.is_some(),
    );
    // Dimmed round the spotlight, not over it: the part being described is
    // the one thing at full brightness.
    if let Some(spot) = chrome.spot.map(|s| s.inset(-6.0)).or(l.spotlight) {
        let shade = p.window.with_alpha(150);
        for r in [
            Rect::new(
                window.x,
                window.y,
                window.width,
                (spot.y - window.y).max(0.0),
            ),
            Rect::new(
                window.x,
                spot.bottom(),
                window.width,
                (window.bottom() - spot.bottom()).max(0.0),
            ),
            Rect::new(window.x, spot.y, (spot.x - window.x).max(0.0), spot.height),
            Rect::new(
                spot.right(),
                spot.y,
                (window.right() - spot.right()).max(0.0),
                spot.height,
            ),
        ] {
            fill_rect(scene, r, shade);
        }
        stroke_rect_rounded(scene, spot, m.corner_radius * 2.0, 2.0, p.accent);
    }
    let radius = m.corner_radius * 2.0;
    fill_rect_rounded(
        scene,
        l.card.inset(-2.0),
        radius + 2.0,
        p.window.with_alpha(120),
    );
    fill_rect_rounded(scene, l.card, radius, p.panel);
    draw_guide_clip(scene, l.media, chrome.media, p);
    stroke_rect_rounded(scene, l.card, radius, 1.0, p.accent.with_alpha(0xa0));
    let centred_y = |r: Rect, h: f32| r.y + (r.height - h) / 2.0;
    let plate = |scene: &mut Scene, r: Rect, lit: bool, primary: bool| {
        let fill = if primary {
            if lit {
                p.accent
            } else {
                p.accent.with_alpha(0xc8)
            }
        } else if lit {
            p.accent.with_alpha(0x48)
        } else {
            p.panel_header
        };
        fill_rect_rounded(scene, r, m.corner_radius, fill);
        stroke_rect_rounded(
            scene,
            r,
            m.corner_radius,
            1.0,
            if lit || primary { p.accent } else { p.border },
        );
    };
    // The step chip: where you are, and a way to jump.
    if !l.steps.is_empty() {
        let lit = chrome.hover == Some(TourHit::Steps);
        plate(scene, l.steps, lit, false);
        if let Some(text) = labels.get_small(chrome.steps) {
            let room = Rect::new(
                l.steps.x + 8.0,
                l.steps.y,
                (l.steps.width - 24.0).max(0.0),
                l.steps.height,
            );
            draw_text_clipped(
                scene,
                text,
                room,
                room.x,
                centred_y(room, text.height),
                p.text,
            );
        }
        let side = (l.steps.height * 0.4).round();
        draw_icon(
            scene,
            crate::icon::Icon::Chevron,
            Rect::new(
                l.steps.right() - side - 6.0,
                centred_y(l.steps, side),
                side,
                side,
            ),
            p.text_muted,
        );
    }
    if !l.close.is_empty() {
        plate(scene, l.close, chrome.hover == Some(TourHit::Close), false);
        if let Some(text) = labels.get(HELP_CLOSE) {
            draw_text_clipped(
                scene,
                text,
                l.close,
                l.close.x + (l.close.width - text.width) / 2.0,
                centred_y(l.close, text.height),
                p.text,
            );
        }
    }
    if let Some(text) = labels.get(page.title) {
        draw_text_clipped(
            scene,
            text,
            l.title,
            l.title.x,
            centred_y(l.title, text.height),
            p.accent,
        );
    }
    let mut y = l.body.y;
    for text in chrome.paragraphs {
        draw_text_clipped(scene, text, l.card, l.body.x, y, p.text);
        y += text.height + 6.0;
    }
    for (at, (r, option)) in l.choices.iter().zip(chrome.choices).enumerate() {
        let chosen = chrome.chosen == Some(at);
        let lit = chrome.hover == Some(TourHit::Choice(at));
        // The one that is set wears the accent like a lit button, so it
        // reads as chosen rather than as greyed out.
        plate(scene, *r, lit || chosen, false);
        if chosen {
            stroke_rect_rounded(scene, r.inset(1.0), m.corner_radius, 2.0, p.accent);
        }
        if let Some(text) = labels.get(option) {
            draw_text_clipped(
                scene,
                text,
                *r,
                r.x + 12.0,
                centred_y(*r, text.height),
                p.text,
            );
        }
    }
    let last = chrome.step + 1 == steps.len();
    for (r, caption, hit, primary) in [
        (l.back, TOUR_BACK, TourHit::Back, false),
        (
            l.next,
            if last { TOUR_DONE } else { TOUR_NEXT },
            TourHit::Next,
            true,
        ),
    ] {
        if r.is_empty() {
            continue;
        }
        plate(scene, r, chrome.hover == Some(hit), primary);
        if let Some(text) = labels.get(caption) {
            draw_text_clipped(
                scene,
                text,
                r,
                r.x + (r.width - text.width) / 2.0,
                centred_y(r, text.height),
                if primary { p.panel } else { p.text },
            );
        }
    }
}

/// The keyboard shortcuts sheet (`canvas::keybinds`): a scrim, a card, and
/// the catalogue on it in columns — a heading per section, and under it one
/// line per binding with the key in a chip and what it does beside it.
fn draw_keybinds(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    window: Rect,
    chrome: &KeybindsChrome<'_>,
) {
    use crate::canvas::{
        KEYBIND_SECTIONS, KEYBINDS_CLOSE, KEYBINDS_HINT, KEYBINDS_LISTENING, KEYBINDS_PRESS,
        KEYBINDS_RESET, KEYBINDS_TITLE, KeybindRow,
    };
    // Drawn over other content: solid grounds (`Palette::solid`).
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    fill_rect(scene, window, p.window.with_alpha(200));
    let l = crate::canvas::keybinds_layout(window, m, chrome.scroll);
    if l.frame.is_empty() {
        return;
    }
    fill_rect_rounded(scene, l.frame, m.corner_radius * 2.0, p.panel);
    stroke_rect_rounded(scene, l.frame, m.corner_radius * 2.0, 1.0, p.border);

    if let Some(text) = labels.get(KEYBINDS_TITLE) {
        draw_text_clipped(
            scene,
            text,
            l.title,
            l.title.x,
            l.title.y + (l.title.height - text.height) / 2.0,
            p.text,
        );
    }
    // The line under the title says what the page is waiting for: the new
    // shortcut while a row listens, what the last one took from whom just
    // after, and how to use the page the rest of the time.
    let (hint, hint_ink) = if chrome.listening.is_some() {
        (KEYBINDS_LISTENING, p.accent)
    } else if !chrome.note.is_empty() {
        (chrome.note, p.text)
    } else {
        (KEYBINDS_HINT, p.text_muted)
    };
    if let Some(text) = labels.get_small(hint) {
        draw_text_clipped(
            scene,
            text,
            l.hint,
            l.hint.x,
            l.hint.y + (l.hint.height - text.height) / 2.0,
            hint_ink,
        );
    }
    // Reset, as a plain button; quiet, because it undoes every change at
    // once and is not the thing most visits are for.
    if !l.reset.is_empty() {
        fill_rect_rounded(scene, l.reset, m.corner_radius, p.panel_header);
        stroke_rect_rounded(scene, l.reset, m.corner_radius, m.border_width, p.border);
        if let Some(text) = labels.get_small(KEYBINDS_RESET) {
            draw_text_clipped(
                scene,
                text,
                l.reset,
                l.reset.x + ((l.reset.width - text.width) / 2.0).max(2.0),
                l.reset.y + (l.reset.height - text.height) / 2.0,
                p.text,
            );
        }
    }
    // The ×, on a plate so it reads as the button it is.
    if !l.close.is_empty() {
        fill_rect_rounded(scene, l.close, m.corner_radius, p.panel_header);
        stroke_rect_rounded(scene, l.close, m.corner_radius, m.border_width, p.border);
        if let Some(text) = labels.get(KEYBINDS_CLOSE) {
            draw_text_clipped(
                scene,
                text,
                l.close,
                l.close.x + (l.close.width - text.width) / 2.0,
                l.close.y + (l.close.height - text.height) / 2.0,
                p.text,
            );
        }
    }

    // The list, clipped to its body: a row half off the top draws its
    // visible half and nothing else, which is what a scrolling list is.
    if l.body.is_empty() {
        return;
    }
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            l.body.x as f64,
            l.body.y as f64,
            l.body.right() as f64,
            l.body.bottom() as f64,
        ),
    );
    for row in &l.rows {
        match row {
            KeybindRow::Heading { section, rect } => {
                let Some(section) = KEYBIND_SECTIONS.get(*section) else {
                    continue;
                };
                // A rule under the heading, the way the panels' headers sit
                // over their bodies, so a section is a block and not a run.
                if let Some(text) = labels.get(section.title) {
                    draw_text_clipped(
                        scene,
                        text,
                        *rect,
                        rect.x,
                        rect.y + (rect.height - text.height) / 2.0,
                        p.accent,
                    );
                }
                fill_rect(
                    scene,
                    Rect::new(rect.x, rect.bottom() - 1.0, rect.width, 1.0),
                    p.grid_line,
                );
            }
            KeybindRow::Bind {
                section,
                index,
                action,
                keys,
                does,
            } => {
                let Some(bind) = KEYBIND_SECTIONS
                    .get(*section)
                    .and_then(|section| section.binds.get(*index))
                else {
                    continue;
                };
                let listening = action.is_some() && *action == chrome.listening;
                // The whole line lights under the pointer — the chip and
                // the words are one target (`keybinds_hit`).
                if action.is_some() && *action == chrome.hover && !listening {
                    fill_rect_rounded(
                        scene,
                        keys.union(does),
                        m.corner_radius,
                        p.accent.with_alpha(0x28),
                    );
                }
                // The key in a chip the width of its text, not the column:
                // a chip that is always the column's width is a table cell.
                // A rebindable chip wears the accent on its edge, so the
                // rows a press can change look pressable and the fixed ones
                // do not; the one listening is filled with it and says so.
                let caption = if listening {
                    KEYBINDS_PRESS.to_string()
                } else {
                    bind.keys(chrome.keymap)
                };
                if let Some(text) = labels.get_small(&caption) {
                    let chip = Rect::new(
                        keys.x,
                        keys.y + 2.0,
                        (text.width + 12.0).min(keys.width),
                        (keys.height - 4.0).max(0.0),
                    );
                    let (fill, edge, ink) = if listening {
                        (p.accent, p.accent, p.window)
                    } else if action.is_some() {
                        (p.panel_header, p.accent.with_alpha(0x90), p.text)
                    } else {
                        (p.panel_header, p.border, p.text)
                    };
                    fill_rect_rounded(scene, chip, m.corner_radius, fill);
                    stroke_rect_rounded(scene, chip, m.corner_radius, 1.0, edge);
                    draw_text_clipped(
                        scene,
                        text,
                        chip,
                        chip.x + ((chip.width - text.width) / 2.0).max(2.0),
                        chip.y + (chip.height - text.height) / 2.0,
                        ink,
                    );
                }
                if let Some(text) = labels.get_small(bind.does()) {
                    draw_text_clipped(
                        scene,
                        text,
                        *does,
                        does.x,
                        does.y + (does.height - text.height) / 2.0,
                        p.text,
                    );
                }
            }
        }
    }
    scene.pop_layer();
}

/// The settings page (`canvas::settings_page`): a scrim, a card, the section
/// list down its left and the chosen section's rows on its right.
///
/// The report it answers is about telling things apart: *"everything looks
/// like a button even when things are just labels"*. So words are drawn as
/// words, on nothing — a name, and a muted line under it — and only the thing
/// you touch has an edge: a button is a raised plate with a verb on it, a
/// choice and a text field are sunken boxes, a slider is a groove with a knob,
/// a switch is a pill. And every one of them answers the pointer: it lights
/// when you are over it, and shows its new state the moment it changes.
fn draw_settings_page(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    window: Rect,
    chrome: &SettingsPageChrome<'_>,
) {
    use crate::canvas::{
        SETTINGS_CLOSE, SETTINGS_EMPTY, SETTINGS_TITLE, SettingControl, SettingsPageHit,
    };
    // Drawn over other content: solid grounds (`Palette::solid`).
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    fill_rect(scene, window, p.window.with_alpha(200));
    let sections = crate::canvas::settings_sections(chrome.controls);
    let l =
        crate::canvas::settings_page_layout(window, m, &sections, chrome.section, chrome.scroll);
    if l.frame.is_empty() {
        return;
    }
    let radius = m.corner_radius * 2.0;
    fill_rect_rounded(scene, l.frame, radius, p.panel);
    stroke_rect_rounded(scene, l.frame, radius, 1.0, p.border);
    let centred_y = |r: Rect, h: f32| r.y + (r.height - h) / 2.0;

    if let Some(text) = labels.get(SETTINGS_TITLE) {
        draw_text_clipped(
            scene,
            text,
            l.title,
            l.title.x,
            centred_y(l.title, text.height),
            p.text,
        );
    }
    if !chrome.status.is_empty()
        && let Some(text) = labels.get_small(chrome.status)
    {
        draw_text_clipped(
            scene,
            text,
            l.status,
            l.status.x,
            centred_y(l.status, text.height),
            p.text_muted,
        );
    }
    if !l.close.is_empty() {
        let lit = chrome.hover == Some(SettingsPageHit::Close);
        fill_rect_rounded(
            scene,
            l.close,
            m.corner_radius,
            if lit {
                p.accent.with_alpha(0x50)
            } else {
                p.panel_header
            },
        );
        stroke_rect_rounded(
            scene,
            l.close,
            m.corner_radius,
            m.border_width,
            if lit { p.accent } else { p.border },
        );
        if let Some(text) = labels.get(SETTINGS_CLOSE) {
            draw_text_clipped(
                scene,
                text,
                l.close,
                l.close.x + (l.close.width - text.width) / 2.0,
                centred_y(l.close, text.height),
                p.text,
            );
        }
    }

    // The section list: the chosen one lit with a bar on its left edge, the
    // one under the pointer on a plate, the rest quiet.
    for (at, (entry, section)) in l.nav.iter().zip(&sections).enumerate() {
        let chosen = at == l.section;
        let lit = chrome.hover == Some(SettingsPageHit::Section(at));
        let plate = entry.inset(2.0);
        if chosen {
            fill_rect_rounded(scene, plate, m.corner_radius, p.accent.with_alpha(0x30));
            fill_rect_rounded(
                scene,
                Rect::new(plate.x, plate.y + 4.0, 3.0, (plate.height - 8.0).max(0.0)),
                1.5,
                p.accent,
            );
        } else if lit {
            fill_rect_rounded(scene, plate, m.corner_radius, p.panel_header);
        }
        let name = chrome
            .entries
            .get(section.heading)
            .map_or("", |e| e.name.as_str());
        if let Some(text) = labels.get(name) {
            draw_text_clipped(
                scene,
                text,
                plate,
                plate.x + 12.0,
                centred_y(plate, text.height),
                if chosen || lit { p.text } else { p.text_muted },
            );
        }
    }
    // A rule between the list and the rows, so the two read as two columns.
    if !l.body.is_empty() && !l.nav.is_empty() {
        fill_rect(
            scene,
            Rect::new((l.body.x - 12.0).round(), l.body.y, 1.0, l.body.height),
            p.grid_line,
        );
    }

    if l.body.is_empty() {
        return;
    }
    if l.rows.is_empty() {
        if let Some(text) = labels.get_small(SETTINGS_EMPTY) {
            draw_text_clipped(
                scene,
                text,
                l.body,
                l.body.x + 12.0,
                l.body.y + 12.0,
                p.text_muted,
            );
        }
        return;
    }
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            l.body.x as f64,
            l.body.y as f64,
            l.body.right() as f64,
            l.body.bottom() as f64,
        ),
    );
    for (at, row) in l.rows.iter().enumerate() {
        let Some(entry) = chrome.entries.get(row.index) else {
            continue;
        };
        let control = chrome
            .controls
            .get(row.index)
            .cloned()
            .unwrap_or(SettingControl::Heading);
        let over_row =
            matches!(chrome.hover, Some(SettingsPageHit::Row { index, .. }) if index == row.index);
        let over_control = chrome.hover
            == Some(SettingsPageHit::Row {
                index: row.index,
                on_control: true,
            });
        let focused = chrome.focus == Some(row.index) || chrome.dragging == Some(row.index);
        let marked = chrome.marked.contains(&row.index);
        if marked {
            // Lit in the accent, so the rows an update added are found
            // without reading the page.
            fill_rect_rounded(scene, row.rect, m.corner_radius, p.accent.with_alpha(0x26));
            stroke_rect_rounded(scene, row.rect.inset(0.75), m.corner_radius, 1.5, p.accent);
        }
        if over_row || focused {
            fill_rect_rounded(
                scene,
                row.rect,
                m.corner_radius,
                p.panel_header.with_alpha(0x90),
            );
        }
        if at + 1 < l.rows.len() {
            fill_rect(
                scene,
                Rect::new(
                    row.rect.x + 12.0,
                    (row.rect.bottom() + 2.0).round(),
                    (row.rect.width - 24.0).max(0.0),
                    1.0,
                ),
                p.grid_line.with_alpha(0x60),
            );
        }
        // Another company's mark beside the control, where the host says
        // its owner requires one — Steinberg's ASIO logo by the rows that
        // offer ASIO (`crate::trademarks`). The words stop short of it.
        let (mut label_rect, mut help_rect) = (row.label, row.help);
        if let Some(Some(crate::canvas::SettingBadge::AsioCompatible)) =
            chrome.badges.get(row.index)
        {
            let badge = crate::trademarks::settings_badge(row.rect, row.control);
            crate::trademarks::draw_asio_logo(scene, badge);
            let stop = (badge.x - 12.0 - label_rect.x).max(0.0);
            label_rect.width = label_rect.width.min(stop);
            help_rect.width = help_rect.width.min(stop);
        }
        if let Some(text) = labels.get(&entry.name) {
            draw_text_clipped(
                scene,
                text,
                label_rect,
                label_rect.x,
                centred_y(label_rect, text.height),
                p.text,
            );
            if marked && let Some(tag) = labels.get_small(SETTING_NEW_TAG) {
                let pad = 5.0;
                let pill = Rect::new(
                    (label_rect.x + text.width + 8.0).round(),
                    centred_y(label_rect, tag.height + 2.0),
                    tag.width + pad * 2.0,
                    tag.height + 2.0,
                );
                if pill.right() <= label_rect.right() {
                    fill_rect_rounded(scene, pill, pill.height / 2.0, p.accent);
                    draw_text(scene, tag, pill.x + pad, pill.y + 1.0, p.window);
                }
            }
        }
        if let Some(help) = chrome.help.get(row.index)
            && let Some(text) = labels.get_small(help)
        {
            draw_text_clipped(
                scene,
                text,
                help_rect,
                help_rect.x,
                centred_y(help_rect, text.height),
                p.text_muted,
            );
        }
        draw_settings_page_control(
            scene,
            theme,
            labels,
            &control,
            &entry.detail,
            row.control,
            over_control,
            focused,
        );
    }
    scene.pop_layer();
}

/// One row's control on the settings page. `lit` while the pointer is on it;
/// `focused` while the arrows are on it or it is being dragged.
#[allow(clippy::too_many_arguments)]
fn draw_settings_page_control(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    control: &crate::canvas::SettingControl,
    value: &str,
    area: Rect,
    lit: bool,
    focused: bool,
) {
    use crate::canvas::SettingControl;
    let p = &theme.palette;
    let m = &theme.metrics;
    if area.is_empty() {
        return;
    }
    let edge = if lit || focused { p.accent } else { p.border };
    let centred_y = |r: Rect, h: f32| r.y + (r.height - h) / 2.0;
    // The value, right-aligned against `right`, in the small face.
    let value_before = |scene: &mut Scene, right: f32, ink: Color| {
        if value.is_empty() {
            return;
        }
        if let Some(text) = labels.get_small(value) {
            let room = Rect::new(area.x, area.y, (right - area.x).max(0.0), area.height);
            let x = (right - text.width).max(area.x);
            draw_text_clipped(scene, text, room, x, centred_y(room, text.height), ink);
        }
    };
    match control {
        SettingControl::Heading => {}
        SettingControl::Button { caption } => {
            if caption.is_empty() {
                // Nothing to press: the value says why, as words.
                value_before(scene, area.right(), p.text_muted);
                return;
            }
            let Some(text) = labels.get_small(caption) else {
                return;
            };
            let width = (text.width + 28.0).max(84.0).min(area.width);
            let plate = Rect::new(area.right() - width, area.y, width, area.height);
            fill_rect_rounded(
                scene,
                plate,
                m.corner_radius,
                if lit {
                    p.accent.with_alpha(0x48)
                } else {
                    p.panel_header
                },
            );
            stroke_rect_rounded(scene, plate, m.corner_radius, 1.0, edge);
            draw_text_clipped(
                scene,
                text,
                plate,
                plate.x + (plate.width - text.width) / 2.0,
                centred_y(plate, text.height),
                p.text,
            );
            // What it is set to — a folder, "Installed" — beside the button.
            value_before(scene, plate.x - 10.0, p.text);
        }
        SettingControl::Slider { fraction } => {
            let groove = crate::canvas::setting_slider_groove(area, m);
            if groove.is_empty() {
                return;
            }
            let groove = Rect::new(groove.x, centred_y(area, 4.0), groove.width, 4.0);
            fill_rect_rounded(scene, groove, 2.0, p.border);
            let handle_x = crate::canvas::setting_slider_x_of(area, *fraction);
            let filled = Rect::new(
                groove.x,
                groove.y,
                (handle_x - groove.x).max(0.0),
                groove.height,
            );
            if !filled.is_empty() {
                fill_rect_rounded(scene, filled, 2.0, p.accent);
            }
            let knob = (area.height * 0.6).round().max(6.0);
            let knob_rect = Rect::new(
                (handle_x - knob / 2.0).clamp(area.x, (groove.right() - knob).max(area.x)),
                centred_y(area, knob),
                knob,
                knob,
            );
            if lit || focused {
                fill_rect_rounded(
                    scene,
                    knob_rect.inset(-3.0),
                    (knob + 6.0) / 2.0,
                    p.accent.with_alpha(0x40),
                );
            }
            fill_rect_rounded(scene, knob_rect, knob / 2.0, p.text);
            stroke_rect_rounded(scene, knob_rect, knob / 2.0, 1.0, edge);
            value_before(scene, area.right(), p.text);
        }
        SettingControl::Switch { on } => {
            let track_h = (area.height * 0.7).round().max(8.0);
            let track_w = (track_h * 1.9).round().min(area.width);
            let track = Rect::new(
                area.right() - track_w,
                centred_y(area, track_h),
                track_w,
                track_h,
            );
            let r = track_h / 2.0;
            fill_rect_rounded(scene, track, r, if *on { p.accent } else { p.border });
            if lit || focused {
                stroke_rect_rounded(scene, track.inset(-2.0), r + 2.0, 1.0, p.accent);
            }
            let knob = track_h - 4.0;
            let knob_x = if *on {
                track.right() - knob - 2.0
            } else {
                track.x + 2.0
            };
            fill_rect_rounded(
                scene,
                Rect::new(knob_x, track.y + 2.0, knob, knob),
                knob / 2.0,
                if *on { p.panel } else { p.text_muted },
            );
            value_before(
                scene,
                track.x - 10.0,
                if *on { p.text } else { p.text_muted },
            );
        }
        SettingControl::Choice { .. } | SettingControl::Text { .. } => {
            // A sunken box holding the value, with the mark of what a press
            // does at its right: a wedge drops down, a pencil types.
            fill_rect_rounded(scene, area, m.corner_radius, p.window);
            stroke_rect_rounded(scene, area, m.corner_radius, 1.0, edge);
            let side = (area.height * 0.45).round();
            let mark = Rect::new(
                area.right() - side - 10.0,
                centred_y(area, side),
                side,
                side,
            );
            let icon = if matches!(control, SettingControl::Choice { .. }) {
                crate::icon::Icon::Chevron
            } else {
                crate::icon::Icon::Pencil
            };
            draw_icon(
                scene,
                icon,
                mark,
                if lit || focused {
                    p.accent
                } else {
                    p.text_muted
                },
            );
            if let Some(text) = labels.get_small(value) {
                let room = Rect::new(
                    area.x + 10.0,
                    area.y,
                    (mark.x - 8.0 - area.x - 10.0).max(0.0),
                    area.height,
                );
                draw_text_clipped(
                    scene,
                    text,
                    room,
                    room.x,
                    centred_y(room, text.height),
                    p.text,
                );
            }
        }
    }
}

/// The transient banner: a rounded bar with the note, and — when the action can
/// be taken back — an Undo button on the right.
fn draw_toast(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    window: Rect,
    text: &str,
    undoable: bool,
) {
    // Drawn over other content: solid grounds (`Palette::solid`).
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    let l = crate::canvas::toast_layout(window, m, undoable);
    if l.frame.is_empty() {
        return;
    }
    fill_rect_rounded(scene, l.frame, m.corner_radius, p.panel_header);
    stroke_rect_rounded(scene, l.frame, m.corner_radius, 1.0, p.grid_line);
    let inset = m.panel_padding.min(l.frame.width / 4.0);
    let text_right = l.undo.map_or(l.frame.right() - inset, |u| u.x - inset);
    if let Some(shaped) = labels.get(text) {
        draw_text_clipped(
            scene,
            shaped,
            Rect::new(
                l.frame.x + inset,
                l.frame.y,
                (text_right - l.frame.x - inset).max(0.0),
                l.frame.height,
            ),
            l.frame.x + inset,
            l.frame.y + (l.frame.height - shaped.height) / 2.0,
            p.text,
        );
    }
    if let Some(undo) = l.undo {
        fill_rect_rounded(scene, undo, m.corner_radius, p.accent);
        if let Some(shaped) = labels.get(UNDO) {
            draw_text_clipped(
                scene,
                shaped,
                undo,
                undo.x + (undo.width - shaped.width) / 2.0,
                undo.y + (undo.height - shaped.height) / 2.0,
                p.window,
            );
        }
    }
}

/// The confirm modal: a scrim over the window, then a card with the question
/// and two buttons — Cancel, and a Remove tinted so it reads as the weighty one.
fn draw_confirm(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    window: Rect,
    question: &str,
    button: &str,
    cancel: &str,
) {
    // Drawn over other content: solid, whatever the theme's panels are.
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    // A scrim, so what is under the modal reads as out of reach.
    fill_rect(scene, window, p.window.with_alpha(190));
    let l = crate::canvas::confirm_layout(window, m);
    if l.frame.is_empty() {
        return;
    }
    fill_rect_rounded(scene, l.frame, m.corner_radius, p.panel);
    stroke_rect_rounded(scene, l.frame, m.corner_radius, 1.0, p.grid_line);
    if let Some(shaped) = labels.get(question) {
        draw_text_clipped(
            scene,
            shaped,
            l.question,
            l.question.x,
            l.question.y + (l.question.height - shaped.height) / 2.0,
            p.text,
        );
    }
    let buttons = [
        (l.cancel, cancel, p.panel_header, p.text),
        (l.confirm, button, p.accent, p.window),
    ];
    for (rect, word, fill, ink) in buttons {
        if rect.is_empty() {
            continue;
        }
        fill_rect_rounded(scene, rect, m.corner_radius, fill);
        if let Some(shaped) = labels.get(word) {
            draw_text_clipped(
                scene,
                shaped,
                rect,
                rect.x + (rect.width - shaped.width) / 2.0,
                rect.y + (rect.height - shaped.height) / 2.0,
                ink,
            );
        }
    }
}

/// A bounce's card: what is running, and a bar for how far it has got.
fn draw_job_card(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    window: Rect,
    label: &str,
    fraction: Option<f32>,
) {
    // Drawn over other content: solid, whatever the theme's panels are.
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    let l = crate::canvas::job_card_layout(window, m);
    if l.frame.is_empty() {
        return;
    }
    fill_rect_rounded(scene, l.frame, m.corner_radius, p.panel);
    stroke_rect_rounded(scene, l.frame, m.corner_radius, 1.0, p.grid_line);
    if let Some(shaped) = labels.get(label) {
        draw_text_clipped(
            scene,
            shaped,
            l.label,
            l.label.x,
            l.label.y + (l.label.height - shaped.height) / 2.0,
            p.text,
        );
    }
    draw_progress_bar(scene, theme, l.bar, fraction);
}

/// "Saved!" on a pill, both fading together as it rises.
fn draw_saved_flash(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    flash: crate::canvas::SavedFlash,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let Some(shaped) = labels.get(crate::canvas::SAVED_FLASH_TEXT) else {
        return;
    };
    let alpha = (flash.alpha.clamp(0.0, 1.0) * 255.0) as u8;
    let pad = m.panel_padding.max(4.0);
    let pill = Rect::new(
        flash.center_x - shaped.width / 2.0 - pad * 1.5,
        flash.center_y - shaped.height / 2.0 - pad * 0.5,
        shaped.width + pad * 3.0,
        shaped.height + pad,
    );
    fill_rect_rounded(scene, pill, pill.height / 2.0, p.accent.with_alpha(alpha));
    draw_text(
        scene,
        shaped,
        flash.center_x - shaped.width / 2.0,
        flash.center_y - shaped.height / 2.0,
        p.window.with_alpha(alpha),
    );
}

/// The save-before-leaving prompt: [`draw_confirm`]'s scrim and card, with
/// three answers — Don't Save, Cancel, and Save in the accent.
fn draw_save_prompt(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    window: Rect,
    question: &str,
) {
    use crate::canvas::{SAVE_PROMPT_DISCARD, SAVE_PROMPT_SAVE};
    // Drawn over other content: solid, whatever the theme's panels are.
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    fill_rect(scene, window, p.window.with_alpha(190));
    let l = crate::canvas::save_prompt_layout(window, m);
    if l.frame.is_empty() {
        return;
    }
    fill_rect_rounded(scene, l.frame, m.corner_radius, p.panel);
    stroke_rect_rounded(scene, l.frame, m.corner_radius, 1.0, p.grid_line);
    if let Some(shaped) = labels.get(question) {
        draw_text_clipped(
            scene,
            shaped,
            l.question,
            l.question.x,
            l.question.y + (l.question.height - shaped.height) / 2.0,
            p.text,
        );
    }
    let buttons = [
        (l.discard, SAVE_PROMPT_DISCARD, p.panel_header, p.text),
        (l.cancel, CONFIRM_CANCEL, p.panel_header, p.text),
        (l.save, SAVE_PROMPT_SAVE, p.accent, p.window),
    ];
    for (rect, word, fill, ink) in buttons {
        if rect.is_empty() {
            continue;
        }
        fill_rect_rounded(scene, rect, m.corner_radius, fill);
        if let Some(shaped) = labels.get(word) {
            draw_text_clipped(
                scene,
                shaped,
                rect,
                rect.x + (rect.width - shaped.width) / 2.0,
                rect.y + (rect.height - shaped.height) / 2.0,
                ink,
            );
        }
    }
}

/// The Share panel (`canvas::share`): a card hanging from the Share button —
/// the code large, who is here with their colours, one line of what is going
/// on, and the way in or out.
fn draw_share_panel(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    window: Rect,
    anchor: Rect,
    share: &ShareNotice<'_>,
) {
    use crate::canvas::{COPY_CODE, FOLLOW, FOLLOWING, NOBODY_YET, REMOVE_PEER, VIEW_ONLY};
    // Over the arrangement: a see-through theme's panel ink let the clips
    // under it through the panel's words.
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    let rows = crate::canvas::share_chat_rows(window, anchor, m, share.role, share.chat);
    let l = crate::canvas::share_panel_layout_full(
        window,
        anchor,
        m,
        share.role,
        share.peers.len(),
        share.missing.len(),
        rows.len(),
    );
    if l.frame.is_empty() {
        return;
    }
    fill_rect_rounded(scene, l.frame, m.corner_radius, p.panel);
    stroke_rect_rounded(scene, l.frame, m.corner_radius, 1.0, p.grid_line);
    draw_line(scene, labels, share.role.title(), l.title, p.text_muted);
    if let Some(code) = share.code
        && !l.code.is_empty()
    {
        fill_rect_rounded(scene, l.code, m.corner_radius, p.window);
        if let Some(shaped) = labels.get_mono(code, l.code_size) {
            draw_text_clipped(
                scene,
                shaped,
                l.code,
                l.code.x + (l.code.width - shaped.width) / 2.0,
                l.code.y + (l.code.height - shaped.height) / 2.0,
                p.text,
            );
        }
        draw_welcome_button(scene, theme, labels, COPY_CODE, l.copy, false);
    }
    // The host's locks: chips lit while on, the way a person's switches are.
    let password = if share.password_on {
        crate::canvas::PASSWORD_ON
    } else {
        crate::canvas::PASSWORD_OFF
    };
    for ((chip, word), on) in l
        .controls
        .iter()
        .zip([
            password,
            crate::canvas::ASK_FIRST,
            crate::canvas::LOCK_SESSION,
        ])
        .zip([share.password_on, share.ask_first, share.locked])
    {
        draw_chip(scene, labels, p, *chip, word, on);
    }
    if !l.share_password.is_empty() {
        draw_welcome_button(
            scene,
            theme,
            labels,
            crate::canvas::SHARE_WITH_PASSWORD,
            l.share_password,
            false,
        );
    }
    for (row, peer) in l.rows.iter().zip(share.peers) {
        if !row.block.is_empty() {
            draw_welcome_button(
                scene,
                theme,
                labels,
                crate::canvas::BLOCK_PEER,
                row.block,
                false,
            );
        }
        let [r, g, b, a] = crate::canvas::peer_colour(peer.colour);
        fill_rect_rounded(
            scene,
            row.swatch,
            row.swatch.width / 2.0,
            Color::rgba(r, g, b, a),
        );
        draw_line(scene, labels, &peer.name, row.name, p.text);
        for ((chip, word), on) in row.allow.iter().zip(crate::canvas::ALLOW).zip([
            peer.permissions.mixer,
            peer.permissions.sounds,
            peer.permissions.plugins,
        ]) {
            draw_chip(scene, labels, p, *chip, word, on);
        }
        if !row.follow.is_empty() {
            if share.following == Some(peer.peer) {
                fill_rect_rounded(scene, row.follow, row.follow.height / 2.0, p.accent);
                if let Some(shaped) = labels.get(FOLLOWING) {
                    draw_text_clipped(
                        scene,
                        shaped,
                        row.follow,
                        row.follow.x + (row.follow.width - shaped.width) / 2.0,
                        row.follow.y + (row.follow.height - shaped.height) / 2.0,
                        p.window,
                    );
                }
            } else {
                draw_welcome_button(scene, theme, labels, FOLLOW, row.follow, false);
            }
        }
        if !row.view_only.is_empty() {
            draw_line(scene, labels, VIEW_ONLY, row.view_only_label, p.text_muted);
            // The settings page's switch, so it reads as one.
            let track = row.view_only;
            let radius = track.height / 2.0;
            fill_rect_rounded(
                scene,
                track,
                radius,
                if peer.view_only { p.accent } else { p.border },
            );
            let knob = (track.height - 2.0).max(0.0);
            let knob_x = if peer.view_only {
                track.right() - knob - 1.0
            } else {
                track.x + 1.0
            };
            fill_rect_rounded(
                scene,
                Rect::new(knob_x, track.y + 1.0, knob, knob),
                knob / 2.0,
                if peer.view_only {
                    p.panel
                } else {
                    p.text_muted
                },
            );
        }
        if !row.remove.is_empty()
            && let Some(shaped) = labels.get(REMOVE_PEER)
        {
            draw_text_clipped(
                scene,
                shaped,
                row.remove,
                row.remove.x + (row.remove.width - shaped.width) / 2.0,
                row.remove.y + (row.remove.height - shaped.height) / 2.0,
                p.text_muted,
            );
        }
    }
    for (rect, (colour, text)) in l.chat.iter().zip(&rows) {
        let [r, g, b, a] = crate::canvas::peer_colour(*colour);
        // A thin bar in the speaker's colour down the left of their rows.
        fill_rect(
            scene,
            Rect::new(rect.x, rect.y + 3.0, 2.0, (rect.height - 6.0).max(0.0)),
            Color::rgba(r, g, b, a),
        );
        let text_rect = Rect::new(
            rect.x + 6.0,
            rect.y,
            (rect.width - 6.0).max(0.0),
            rect.height,
        );
        draw_line(scene, labels, text, text_rect, p.text);
    }
    if !l.say.is_empty() {
        draw_welcome_button(
            scene,
            theme,
            labels,
            crate::canvas::SAY_SOMETHING,
            l.say,
            false,
        );
    }
    if !l.nobody.is_empty() {
        draw_line(scene, labels, NOBODY_YET, l.nobody, p.text_muted);
    }
    // What this computer has not got: the heading in the alarm colour a
    // missing plugin's slot is drawn in, each thing in the text colour and
    // where and why beneath it, muted.
    if !l.missing_title.is_empty() {
        draw_line(
            scene,
            labels,
            crate::canvas::MISSING_HERE,
            l.missing_title,
            p.meter_peak,
        );
    }
    if !l.fetch_again.is_empty() {
        draw_line(
            scene,
            labels,
            crate::canvas::FETCH_AGAIN,
            l.fetch_again,
            p.accent,
        );
    }
    for ((what, detail), item) in l.missing.iter().zip(share.missing) {
        draw_line(scene, labels, &item.what, *what, p.text);
        draw_line(scene, labels, &item.detail, *detail, p.text_muted);
    }
    if !l.missing_more.is_empty() {
        let more = crate::canvas::missing_more_words(share.missing.len() - l.missing.len());
        draw_line(scene, labels, &more, l.missing_more, p.text_muted);
    }
    let (first, second) = crate::canvas::status_lines(share.status);
    let line = l.status.height / 2.0;
    for (i, words) in [first, second].into_iter().enumerate() {
        let rect = Rect::new(
            l.status.x,
            l.status.y + i as f32 * line,
            l.status.width,
            line,
        );
        draw_line(scene, labels, words, rect, p.text_muted);
    }
    draw_welcome_button(scene, theme, labels, share.role.primary(), l.primary, false);
    if let Some(join) = share.role.join() {
        draw_welcome_button(scene, theme, labels, join, l.join, false);
    }
}

/// One of the Share panel's switch chips: `word` in a pill, lit while `on`
/// the way the view-only switch is lit while on.
fn draw_chip(
    scene: &mut Scene,
    labels: &Labels,
    p: &crate::theme::Palette,
    chip: Rect,
    word: &str,
    on: bool,
) {
    if chip.is_empty() {
        return;
    }
    if on {
        fill_rect_rounded(scene, chip, chip.height / 2.0, p.accent.with_alpha(0x55));
    }
    stroke_rect_rounded(
        scene,
        chip,
        chip.height / 2.0,
        1.0,
        if on { p.accent } else { p.border },
    );
    if let Some(shaped) = labels.get(word) {
        draw_text_clipped(
            scene,
            shaped,
            chip,
            chip.x + (chip.width - shaped.width) / 2.0,
            chip.y + (chip.height - shaped.height) / 2.0,
            if on { p.text } else { p.text_muted },
        );
    }
}

/// A session's question (`canvas::choice_prompt_layout`): a scrim, the
/// question a line at a time, and the answers — the default in the accent.
fn draw_question(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    window: Rect,
    question: &QuestionNotice<'_>,
) {
    // Drawn over other content: solid grounds (`Palette::solid`).
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    fill_rect(scene, window, p.window.with_alpha(190));
    let l = crate::canvas::choice_prompt_layout(
        window,
        m,
        question.lines.len(),
        question.buttons.len(),
    );
    if l.frame.is_empty() {
        return;
    }
    fill_rect_rounded(scene, l.frame, m.corner_radius, p.panel);
    stroke_rect_rounded(scene, l.frame, m.corner_radius, 1.0, p.grid_line);
    for (line, rect) in question.lines.iter().zip(&l.lines) {
        draw_line(scene, labels, line, *rect, p.text);
    }
    for (i, (word, rect)) in question.buttons.iter().zip(&l.buttons).enumerate() {
        let (fill, ink) = if i == question.default {
            (p.accent, p.window)
        } else {
            (p.panel_header, p.text)
        };
        fill_rect_rounded(scene, *rect, m.corner_radius, fill);
        if let Some(shaped) = labels.get(word) {
            draw_text_clipped(
                scene,
                shaped,
                *rect,
                rect.x + (rect.width - shaped.width) / 2.0,
                rect.y + (rect.height - shaped.height) / 2.0,
                ink,
            );
        }
    }
}

/// The start menu (`canvas::welcome`).
///
/// One card on the window's ground. The logo is drawn in the theme's text
/// ink (see [`crate::branding`]) so it is a mark on the light theme too; the
/// two ways in are the biggest things on the card; the update offer is
/// smaller, because it is an offer; and the footer says who made it, with
/// the links in the accent so they read as links.
pub fn draw_welcome(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &WelcomeChrome<'_>) {
    use crate::canvas::{
        FOOTER_TEXT, LOGS_LABEL, NEW_PROJECT_LABEL, NOTHING_RECENT, OPEN_PROJECT_LABEL,
        RECENT_HEADING, REPOSITORY_LABEL, WEBSITE_LABEL, WelcomeHit,
    };
    let p = &theme.palette;
    let m = &theme.metrics;
    let l = &chrome.layout;
    let hot = |hit: WelcomeHit| chrome.hover == Some(hit);

    // The card.
    fill_rect_rounded(scene, l.frame, m.corner_radius * 2.0, p.panel);
    stroke_rect_rounded(
        scene,
        l.frame,
        m.corner_radius * 2.0,
        m.border_width,
        p.border,
    );

    // The mark, scaled into its square.
    let logo = crate::branding::logo(p.text);
    if logo.width > 0 && !l.logo.is_empty() {
        let scale = (l.logo.width / logo.width as f32) as f64;
        scene.draw_image(
            &logo,
            Affine::translate((l.logo.x as f64, l.logo.y as f64)) * Affine::scale(scale),
        );
    }

    // The name and the version beside it.
    draw_text_clipped(
        scene,
        chrome.title,
        l.title,
        l.title.x,
        l.title.y + (l.title.height - chrome.title.height) / 2.0,
        p.text,
    );
    draw_line(scene, labels, chrome.version, l.version, p.text_muted);
    draw_welcome_link_left(
        scene,
        theme,
        labels,
        crate::canvas::WHATS_NEW_LABEL,
        l.whats_new,
        hot(WelcomeHit::WhatsNew),
    );

    // What the check found, and the offer if there is one.
    draw_text_clipped(
        scene,
        chrome.update,
        l.update,
        l.update.x,
        l.update.y,
        p.text_muted,
    );
    if let (Some(button), Some(rect)) = (chrome.recover_button, l.recover_button) {
        draw_welcome_button(scene, theme, labels, button, rect, hot(WelcomeHit::Recover));
    }
    if let (Some(button), Some(rect)) = (chrome.update_button, l.update_button) {
        draw_welcome_button(scene, theme, labels, button, rect, hot(WelcomeHit::Update));
    } else if let (Some(progress), Some(rect)) = (chrome.progress, l.update_button) {
        draw_progress_bar(scene, theme, rect, progress);
    }

    // What the card has to say, just above the way out of it — in the
    // accent, not the warning ink. Ty: *"dont make it red bc that makes it
    // look like somethings wrong even when its not."* Most of what lands
    // here is "Enter reopens …" or a picker that was cancelled.
    // At the foot of its room, so a one-line note sits just above the
    // buttons and a longer one grows upward.
    draw_text_clipped(
        scene,
        chrome.message,
        l.message,
        l.message.x,
        (l.message.bottom() - chrome.message.height).max(l.message.y),
        p.accent,
    );

    // The two ways in.
    draw_welcome_button(
        scene,
        theme,
        labels,
        NEW_PROJECT_LABEL,
        l.new_button,
        hot(WelcomeHit::NewProject),
    );
    draw_welcome_button(
        scene,
        theme,
        labels,
        OPEN_PROJECT_LABEL,
        l.open_button,
        hot(WelcomeHit::OpenProject),
    );
    draw_welcome_button(
        scene,
        theme,
        labels,
        crate::canvas::JOIN_LABEL,
        l.join_button,
        hot(WelcomeHit::Join),
    );

    // Learning Fontelle: on first launch a card that says what it is, with
    // a way to say no; after that, a button, always there.
    if let Some(card) = l.learn_card {
        fill_rect_rounded(scene, card, m.corner_radius, p.accent.with_alpha(0x22));
        stroke_rect_rounded(scene, card, m.corner_radius, 1.0, p.accent.with_alpha(0x90));
        if let Some(area) = l.learn_text
            && let Some(text) = labels.get(crate::canvas::LEARN_OFFER)
        {
            draw_text_clipped(
                scene,
                text,
                area,
                area.x,
                area.y + (area.height - text.height) / 2.0,
                p.text,
            );
        }
    }
    if !l.learn.is_empty() {
        let caption = if l.learn_card.is_some() {
            crate::canvas::LEARN_TAKE
        } else {
            crate::canvas::LEARN_BUTTON
        };
        draw_welcome_button(
            scene,
            theme,
            labels,
            caption,
            l.learn,
            hot(WelcomeHit::Learn),
        );
    }
    if let Some(dismiss) = l.learn_dismiss {
        draw_welcome_button(
            scene,
            theme,
            labels,
            crate::canvas::LEARN_DISMISS,
            dismiss,
            hot(WelcomeHit::DismissLearn),
        );
    }

    // The ASIO credit: Steinberg's logo as their file has it, and the
    // attribution beside it (`crate::trademarks`).
    if let (Some(credit), Some(words)) = (l.asio_credit, chrome.asio_credit) {
        crate::trademarks::draw_asio_logo(scene, credit.logo);
        draw_text_clipped(
            scene,
            words,
            credit.text,
            credit.text.x,
            credit.text.y + ((credit.text.height - words.height) / 2.0).max(0.0),
            p.text_muted,
        );
    }

    // The recent list.
    draw_line(scene, labels, RECENT_HEADING, l.recent_heading, p.text);
    if let Some(empty) = l.empty_recent {
        draw_line(scene, labels, NOTHING_RECENT, empty, p.text_muted);
    }
    for (i, row) in l.rows.iter().enumerate() {
        let Some(project) = chrome.recent.get(i) else {
            break;
        };
        if hot(WelcomeHit::Recent(i)) || hot(WelcomeHit::Forget(i)) {
            fill_rect_rounded(scene, row.frame, m.corner_radius, p.panel_header);
        }
        // A project whose bundle has gone is drawn in the muted ink, name
        // and all: still a row, so it can be forgotten on purpose, but not
        // one that promises to open.
        let name_ink = if project.exists { p.text } else { p.text_muted };
        let name_area = Rect::new(
            row.frame.x,
            row.frame.y,
            (row.frame.width - row.forget.width - m.panel_padding).max(0.0),
            row.frame.height / 2.0,
        );
        if let Some(text) = labels.get(&project.name) {
            draw_text_clipped(
                scene,
                text,
                name_area,
                name_area.x + m.panel_padding,
                name_area.y + (name_area.height - text.height) / 2.0 + 2.0,
                name_ink,
            );
        }
        let path_area = Rect::new(
            name_area.x,
            row.frame.y + row.frame.height / 2.0,
            name_area.width,
            row.frame.height / 2.0,
        );
        if let Some(text) = labels.get_small(&project.path.display().to_string()) {
            draw_text_clipped(
                scene,
                text,
                path_area,
                path_area.x + m.panel_padding,
                path_area.y + (path_area.height - text.height) / 2.0 - 2.0,
                p.text_muted,
            );
        }
        // The ×: quiet until the pointer is on it, warning-coloured then,
        // because it forgets something.
        let cross_ink = if hot(WelcomeHit::Forget(i)) {
            p.meter_peak
        } else {
            p.text_muted
        };
        if let Some(text) = labels.get("\u{00d7}") {
            draw_text_clipped(
                scene,
                text,
                row.forget,
                row.forget.x + (row.forget.width - text.width) / 2.0,
                row.forget.y + (row.forget.height - text.height) / 2.0,
                cross_ink,
            );
        }
    }

    // The `?` in the corner: a plate like the buttons, the glyph from the
    // icon set, lit under the pointer.
    for (frame, icon, what) in [
        (l.help, crate::icon::Icon::Help, WelcomeHit::Help),
        (l.settings, crate::icon::Icon::Gear, WelcomeHit::Settings),
    ] {
        if frame.is_empty() {
            continue;
        }
        let lit = hot(what);
        fill_rect_rounded(
            scene,
            frame,
            m.corner_radius,
            if lit { p.accent } else { p.panel_header },
        );
        stroke_rect_rounded(scene, frame, m.corner_radius, m.border_width, p.border);
        draw_icon(
            scene,
            icon,
            frame.inset(frame.height * 0.2),
            if lit { p.window } else { p.text },
        );
    }

    // The footer: who made it, and where they are.
    draw_line(scene, labels, FOOTER_TEXT, l.footer, p.text_muted);
    draw_welcome_link(
        scene,
        theme,
        labels,
        WEBSITE_LABEL,
        l.website,
        hot(WelcomeHit::Website),
    );
    draw_welcome_link(
        scene,
        theme,
        labels,
        REPOSITORY_LABEL,
        l.repository,
        hot(WelcomeHit::Repository),
    );
    draw_welcome_link(
        scene,
        theme,
        labels,
        LOGS_LABEL,
        l.logs,
        hot(WelcomeHit::Logs),
    );
    if !l.support_link.is_empty() {
        draw_welcome_link(
            scene,
            theme,
            labels,
            crate::canvas::SUPPORT_LINK_LABEL,
            l.support_link,
            hot(WelcomeHit::SupportFontelle),
        );
    }
    if !l.report_link.is_empty() {
        draw_welcome_link(
            scene,
            theme,
            labels,
            crate::canvas::REPORT_LINK_LABEL,
            l.report_link,
            hot(WelcomeHit::ReportIssue),
        );
    }

    // The support line (hub card 0427): quiet words in the muted ink, the
    // address in the accent as the link it is — the whole line answers the
    // pointer — and a × that only warms when pointed at.
    if let Some(line) = l.support {
        let said = chrome.notice.unwrap_or(crate::canvas::StartLine::Support);
        let lead = labels.get(said.lead());
        let lead_w = lead.map_or(0.0, |t| t.width);
        if let Some(text) = lead {
            draw_text_clipped(
                scene,
                text,
                line,
                line.x,
                line.y + (line.height - text.height) / 2.0,
                p.text_muted,
            );
        }
        if let Some(text) = labels.get(said.link()) {
            let ink = if hot(WelcomeHit::Support) {
                p.text
            } else {
                p.accent
            };
            let x = line.x + lead_w;
            let y = line.y + (line.height - text.height) / 2.0;
            draw_text_clipped(scene, text, line, x, y, ink);
            fill_rect(
                scene,
                Rect::new(
                    x,
                    y + text.height - 1.0,
                    text.width.min((line.right() - x).max(0.0)),
                    1.0,
                ),
                ink,
            );
        }
    }
    if let (Some(cross), Some(text)) = (l.support_dismiss, labels.get("\u{00d7}")) {
        let ink = if hot(WelcomeHit::DismissSupport) {
            p.text
        } else {
            p.text_muted
        };
        draw_text_clipped(
            scene,
            text,
            cross,
            cross.x + (cross.width - text.width) / 2.0,
            cross.y + (cross.height - text.height) / 2.0,
            ink,
        );
    }
}

/// How big the outward mark after a link that leaves the app is.
const OUTWARD_MARK: f32 = 8.0;

/// ↗, drawn rather than set: the chrome's own faces have no arrow for it,
/// and a fallback face found on one system and not another would make the
/// mark a box on the other.
fn draw_outward_mark(scene: &mut Scene, area: Rect, ink: Color) {
    let (left, top) = (area.x as f64, area.y as f64);
    let (right, bottom) = (area.right() as f64, area.bottom() as f64);
    let mut path = BezPath::new();
    path.move_to((left + 0.5, bottom - 0.5));
    path.line_to((right - 0.5, top + 0.5));
    path.move_to((left + 2.5, top + 0.5));
    path.line_to((right - 0.5, top + 0.5));
    path.line_to((right - 0.5, bottom - 2.5));
    scene.stroke(
        &Stroke::new(1.25),
        Affine::IDENTITY,
        ink.to_peniko(),
        None,
        &path,
    );
}

/// One shaped string, left-aligned and vertically centred in `area`.
fn draw_line(scene: &mut Scene, labels: &Labels, caption: &str, area: Rect, ink: Color) {
    let Some(text) = labels.get(caption) else {
        return;
    };
    draw_text_clipped(
        scene,
        text,
        area,
        area.x,
        area.y + (area.height - text.height) / 2.0,
        ink,
    );
}

/// A start-menu button: a plate with its label centred, lit in the accent
/// under the pointer.
/// A progress bar: the trough in the panel's header ink, the fill in the
/// accent to `fraction` of it — or, when the size is not known, a third of
/// the trough marching along it, its position taken from the clock so it
/// moves without anybody keeping a counter.
fn draw_progress_bar(scene: &mut Scene, theme: &Theme, rect: Rect, fraction: Option<f32>) {
    let p = &theme.palette;
    let m = &theme.metrics;
    // A bar the height of a thin button, centred in the slot it was given.
    let height = (rect.height * 0.5).max(6.0);
    let trough = Rect::new(
        rect.x,
        rect.y + (rect.height - height) / 2.0,
        rect.width,
        height,
    );
    fill_rect_rounded(scene, trough, m.corner_radius, p.panel_header);
    let fill = match fraction {
        Some(fraction) => Rect::new(
            trough.x,
            trough.y,
            trough.width * fraction.clamp(0.0, 1.0),
            trough.height,
        ),
        None => {
            let phase = (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() % 1500)
                .unwrap_or(0)) as f32
                / 1500.0;
            let width = trough.width / 3.0;
            let x = trough.x + (trough.width + width) * phase - width;
            let left = x.max(trough.x);
            let right = (x + width).min(trough.x + trough.width);
            Rect::new(left, trough.y, (right - left).max(0.0), trough.height)
        }
    };
    if fill.width > 0.0 {
        fill_rect_rounded(scene, fill, m.corner_radius, p.accent);
    }
    stroke_rect_rounded(scene, trough, m.corner_radius, m.border_width, p.border);
}

fn draw_welcome_button(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    caption: &str,
    area: Rect,
    hot: bool,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let (plate, ink) = if hot {
        (p.accent, p.window)
    } else {
        (p.panel_header, p.text)
    };
    fill_rect_rounded(scene, area, m.corner_radius, plate);
    stroke_rect_rounded(scene, area, m.corner_radius, m.border_width, p.border);
    let Some(text) = labels.get(caption) else {
        return;
    };
    draw_text_clipped(
        scene,
        text,
        area,
        area.x + (area.width - text.width) / 2.0,
        area.y + (area.height - text.height) / 2.0,
        ink,
    );
}

/// A footer link: accent ink with a rule under it, brighter under the
/// pointer. Right-aligned in its cell, so the two sit flush with the card's
/// edge whatever their lengths.
/// [`draw_welcome_link`], its words at the left of `area` — under the
/// version, lined up with it.
fn draw_welcome_link_left(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    caption: &str,
    area: Rect,
    hot: bool,
) {
    if area.is_empty() {
        return;
    }
    let Some(text) = labels.get(caption) else {
        return;
    };
    let fitted = Rect::new(area.x, area.y, text.width.min(area.width), area.height);
    draw_welcome_link(scene, theme, labels, caption, fitted, hot);
}

fn draw_welcome_link(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    caption: &str,
    area: Rect,
    hot: bool,
) {
    let p = &theme.palette;
    let Some(text) = labels.get(caption) else {
        return;
    };
    let ink = if hot { p.text } else { p.accent };
    let x = area.x + (area.width - text.width).max(0.0);
    let y = area.y + (area.height - text.height) / 2.0;
    draw_text_clipped(scene, text, area, x, y, ink);
    fill_rect(
        scene,
        Rect::new(x, y + text.height - 1.0, text.width.min(area.width), 1.0),
        ink,
    );
}

/// The hover tip (see [`crate::tooltip`]).
/// Everything a floating editor window draws (TDD §7.2, §12, §13.4).
///
/// The three panels behind this were tabs of the editor column until §7.5's
/// plugin hosting made that untenable — a VST or CLAP editor is handed a
/// parent window and draws into it, so a thing that can only be a tab is a
/// thing the plugin path cannot be built on. The *drawing* did not change: the
/// same three functions take the same three chromes, against a body rectangle
/// that is now a window's rather than a column's.
// Eight, because a floating editor window is made of eight things: a scene, a
// theme, a layout, the shaped labels, its title, its panel, its preset bar and
// the menu that may be open over it. A struct to carry them would be a struct
// that exists to satisfy a lint.
#[allow(clippy::too_many_arguments)]
pub fn draw_editor_window(
    scene: &mut Scene,
    theme: &Theme,
    layout: &PanelLayout,
    labels: &Labels,
    title: &TextLayout,
    chrome: &EditorWindowChrome<'_>,
    // The preset bar, when this window is showing a device that can have one.
    // Every editor window carries it (§P.7) — every one but the audio clip
    // editor, whose subject is a clip and not a device.
    preset: Option<&PresetBarChrome<'_>>,
    // The right-click menu, when the one that is open belongs to *this*
    // window — a knob's, opened on the instrument editor.
    menu: Option<&crate::canvas::ContextMenu>,
    // And its name prompt's field, when that menu is one.
    field: Option<&TextFieldChrome>,
    // A row from the browser held over *this* window — the instrument
    // window's name field takes one (§the rack's own rule, applied to the
    // window that shows one channel).
    carry: Option<&CarryChrome<'_>>,
) {
    // The bridge is painted in its own palette, dark under both themes —
    // `Theme::for_bridge` says why — and everything drawn in its window
    // with it: the header, the preset bar, a menu, a field, the chip.
    let bridge;
    let paper;
    let theme = match chrome {
        EditorWindowChrome::Flopsynth(_) | EditorWindowChrome::Analyze(_) => {
            bridge = theme.for_bridge();
            &bridge
        }
        // The pad's header and preset bar are painted in the pad's own theme
        // too, so that a window in *amber* is an amber window rather than an
        // amber page in a teal frame.
        EditorWindowChrome::Notepad(notepad) => {
            paper = theme.for_notepad(&notepad.ink);
            &paper
        }
        _ => theme,
    };
    let m = &theme.metrics;
    let p = &theme.palette;

    fill_rect(scene, layout.frame, p.window);
    fill_rect(scene, layout.header, p.panel_header);
    draw_text(
        scene,
        title,
        layout.header.x + m.panel_padding,
        layout.header.y + (layout.header.height - title.height) / 2.0,
        p.text,
    );

    if let Some(preset) = preset {
        draw_preset_bar(
            scene,
            theme,
            labels,
            &preset.layout,
            preset.view,
            preset.hover,
        );
    }

    match chrome {
        EditorWindowChrome::Instrument(Some(instrument)) => {
            draw_instrument(scene, theme, labels, instrument)
        }
        // A channel with no soundfont on it: say so, rather than leaving an
        // empty window that looks broken.
        EditorWindowChrome::Instrument(None) => {
            draw_label(scene, labels, NO_INSTRUMENT, layout.body, m, p.text_muted)
        }
        EditorWindowChrome::EmptyInstrument(said) => {
            draw_label(scene, labels, said, layout.body, m, p.text_muted)
        }
        EditorWindowChrome::Singer(singer) => {
            singer_panel::draw_singer_panel(scene, theme, labels, singer)
        }
        EditorWindowChrome::Suite(suite) => {
            soundfont_suite::draw_soundfont_suite(scene, theme, labels, suite)
        }

        EditorWindowChrome::Flopsynth(flopsynth) => {
            draw_flopsynth(scene, theme, labels, flopsynth);
            draw_flopsynth_overlays(scene, theme, labels, flopsynth);
        }
        EditorWindowChrome::Tune(tune) => draw_tune(scene, theme, labels, tune),
        EditorWindowChrome::Effect(effect) => draw_effect(scene, theme, labels, effect),
        EditorWindowChrome::Insert(insert) => draw_instrument(scene, theme, labels, insert),
        EditorWindowChrome::AudioClip(clip) => {
            draw_audio_editor(scene, theme, labels, clip);
            let button = crate::canvas::audio_analyze_button(layout.header);
            if !button.is_empty() {
                draw_welcome_button(
                    scene,
                    theme,
                    labels,
                    crate::canvas::ANALYZE_CLIP,
                    button,
                    false,
                );
            }
        }
        EditorWindowChrome::Notepad(notepad) => draw_notepad(scene, theme, labels, notepad),
        EditorWindowChrome::DisgustingBeat(disgusting_beat) => {
            draw_disgusting_beat(scene, theme, labels, disgusting_beat)
        }
        EditorWindowChrome::Analyze(analyze) => {
            analyze::draw_analyze(scene, theme, labels, analyze)
        }
    }

    draw_context_menu(scene, theme, labels, menu, field);
    if let Some(carry) = carry {
        draw_carry(scene, theme, labels, carry);
    }
}

/// The audio clip editor (TDD §15.1).
///
/// *"double clicking on an audio clip should open a menu that lets me make
/// changes to that audio."* The rows are this window's own shape — a name, a
/// value, a click that steps it — and across the top is the clip's own
/// waveform, because a fade you cannot see is a fade you are aiming blind.
fn draw_audio_editor(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &AudioEditorChrome<'_>,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let l = &chrome.layout;

    // The waveform, against a ground of its own so the strip reads as a
    // picture rather than as the top of the list.
    if !l.waveform.is_empty() {
        fill_rect_rounded(scene, l.waveform, m.corner_radius, p.panel_header);
        let area = l.waveform.inset(3.0);
        if !area.is_empty() && !chrome.preview.peaks.is_empty() {
            let middle = area.y + area.height / 2.0;
            let half = area.height / 2.0;
            // A rule down the middle: zero, so a quiet take reads as quiet
            // rather than as an empty box.
            fill_rect(
                scene,
                Rect::new(area.x, middle, area.width, 1.0),
                p.grid_line,
            );
            let peaks = &chrome.preview.peaks;
            let mut x = area.x;
            while x < area.right() {
                let t = ((x - area.x) / area.width).clamp(0.0, 1.0);
                let bucket = ((t * peaks.len() as f32) as usize).min(peaks.len() - 1);
                let (low, high) = peaks[bucket];
                // Through the same bend the player and the block use, so
                // the three pictures of a fade are one picture.
                let mut gain = 1.0;
                if chrome.preview.fade_in > 0.0 {
                    let along = (t / chrome.preview.fade_in).clamp(0.0, 1.0);
                    gain *= fontelle_types::bend(f64::from(along), chrome.preview.fade_in_tension)
                        as f32;
                }
                if chrome.preview.fade_out > 0.0 {
                    let along = ((1.0 - t) / chrome.preview.fade_out).clamp(0.0, 1.0);
                    gain *= fontelle_types::bend(f64::from(along), chrome.preview.fade_out_tension)
                        as f32;
                }
                let top = middle - (high.clamp(-1.0, 1.0) * half * gain).max(0.0);
                let bottom = middle - (low.clamp(-1.0, 1.0) * half * gain).min(0.0);
                fill_rect(
                    scene,
                    Rect::new(x, top.min(middle), 1.0, (bottom - top).max(1.0)),
                    p.accent,
                );
                x += 1.0;
            }
        }
    }

    for (field, rect) in &l.rows {
        if rect.is_empty() {
            continue;
        }
        use crate::canvas::AudioControl;
        let control = crate::canvas::audio_row_control(*field);
        // A knob is a cell of its own — the dial, then its name and value under
        // it — not a name-and-track row, so it is drawn and the rest skipped.
        if control == AudioControl::Knob {
            draw_audio_knob(scene, theme, labels, chrome, *field, *rect);
            continue;
        }
        // A filter block's header and the button under the stack (#63).
        if control == AudioControl::Block {
            draw_filter_block_header(scene, theme, labels, chrome, *field, *rect);
            continue;
        }
        if control == AudioControl::Button {
            let hot = chrome.hover == Some(*field);
            let button = rect.inset(2.0);
            fill_rect_rounded(
                scene,
                button,
                m.corner_radius,
                if hot { p.selection } else { p.panel_header },
            );
            // Outlined, so it reads as a button before a hand is over it.
            stroke_rect_rounded(scene, button, m.corner_radius, 1.0, p.border);
            let caption = crate::canvas::audio_row_caption(chrome.clip, *field);
            if let Some(text) = labels.get(caption.as_ref()) {
                draw_text_clipped(
                    scene,
                    text,
                    button,
                    button.x + (button.width - text.width) / 2.0,
                    button.y + (button.height - text.height) / 2.0,
                    p.text,
                );
            }
            continue;
        }
        let heading = control == AudioControl::None;
        if !heading && chrome.hover == Some(*field) {
            fill_rect_rounded(scene, rect.inset(1.0), m.corner_radius, p.panel_header);
        }
        let inset = m.panel_padding.min(rect.width);
        let caption = crate::canvas::audio_row_caption(chrome.clip, *field);
        if let Some(text) = labels.get(caption.as_ref()) {
            draw_text_clipped(
                scene,
                text,
                *rect,
                rect.x + inset,
                rect.y + (rect.height - text.height) / 2.0,
                if heading { p.text_muted } else { p.text },
            );
        }
        let value = crate::canvas::audio_row_value_at(
            chrome.clip,
            *field,
            chrome.sample_rate,
            chrome.route_label,
        );
        let track = crate::canvas::audio_row_control_rect(*rect, m);
        // The control itself, under the number. Which one it is is the row's
        // to say (`AudioControl`), so the panel cannot draw a track over
        // something that is clicked or a switch over something that is
        // dragged.
        match control {
            AudioControl::None => {}
            // Handled above, before the row-style label and track are drawn.
            AudioControl::Knob | AudioControl::Block | AudioControl::Button => {}
            AudioControl::Slider => draw_audio_track(scene, theme, chrome, *field, track),
            AudioControl::Switch => {
                let on = crate::canvas::audio_row_is_on(chrome.clip, *field);
                draw_audio_switch(scene, theme, track, on);
            }
            // A field with a chevron on it, which is what a drop-down looks
            // like everywhere: the list is a press away, not eighteen.
            AudioControl::Choice => {
                fill_rect_rounded(scene, track, m.corner_radius, p.panel_header);
                draw_chevron(scene, track, p.text_muted);
            }
        }
        // A switch says which way it is by *being* that way; the word "on"
        // beside a pill that is visibly on is a word nobody reads.
        if value.is_empty() || control == AudioControl::Switch {
            continue;
        }
        // Over the control, right-aligned, so a column of values reads down
        // the panel — and so a track's number is on the track rather than
        // beside it, where it would need a column of its own.
        let Some(text) = labels.get(&value) else {
            continue;
        };
        let right = match control {
            // Clear of the chevron.
            AudioControl::Choice => track.right() - CHEVRON_PX * 2.0,
            _ => track.right() - inset.min(track.width / 4.0),
        };
        draw_text_clipped(
            scene,
            text,
            rect.union(&track),
            right - text.width,
            rect.y + (rect.height - text.height) / 2.0,
            if control == AudioControl::Slider {
                p.text
            } else {
                p.accent
            },
        );
    }
    // Where a carried filter block would land (#63).
    if let Some(y) = chrome.drop_line {
        fill_rect(
            scene,
            Rect::new(l.waveform.x, y - 1.0, l.waveform.width, 2.0),
            p.accent,
        );
    }
}

/// A filter block's header (#63): a grip of three lines at the front, the
/// block's name by its place in the stack, its bypass switch (on is heard),
/// and a bin at the end. A bypassed block's name is greyed, so a stack read
/// down the panel says which blocks are doing anything.
fn draw_filter_block_header(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &AudioEditorChrome<'_>,
    field: crate::canvas::AudioField,
    row: Rect,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let Some(id) = crate::canvas::audio_row_block(field) else {
        return;
    };
    let bypassed = chrome
        .clip
        .filter_block(id)
        .is_some_and(|block| block.bypass);
    let carried = chrome.carried == Some(id);
    let ground = if carried || chrome.hover == Some(field) {
        p.selection
    } else {
        p.panel_header
    };
    fill_rect_rounded(scene, row.inset(1.0), m.corner_radius, ground);
    let parts = crate::canvas::filter_block_parts(row, m);
    // The grip: three short rules, the mark every list uses for "move me".
    let g = parts.grip;
    let w = (g.width * 0.45).max(4.0);
    for i in 0..3 {
        let y = g.y + g.height / 2.0 + (i as f32 - 1.0) * 4.0;
        fill_rect(
            scene,
            Rect::new(g.x + (g.width - w) / 2.0, y.round() - 0.5, w, 1.5),
            p.text_muted,
        );
    }
    let caption = crate::canvas::audio_row_caption(chrome.clip, field);
    if let Some(text) = labels.get(caption.as_ref()) {
        draw_text_clipped(
            scene,
            text,
            parts.name,
            parts.name.x,
            row.y + (row.height - text.height) / 2.0,
            if bypassed { p.text_muted } else { p.text },
        );
    }
    draw_audio_switch(scene, theme, parts.bypass, !bypassed);
    draw_icon(
        scene,
        crate::icon::Icon::Trash,
        parts.remove.inset((parts.remove.height * 0.2).max(2.0)),
        p.text_muted,
    );
}

/// One knob cell on the audio clip editor: the dial, its name under it, and its
/// value under that — the FL-style control for a compact continuous param.
fn draw_audio_knob(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &AudioEditorChrome<'_>,
    field: crate::canvas::AudioField,
    cell: Rect,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let hot = chrome.hover == Some(field);
    if hot {
        fill_rect_rounded(scene, cell.inset(1.0), m.corner_radius, p.panel_header);
    }
    let knob = crate::canvas::audio_knob_rect(cell, m);
    if knob.is_empty() {
        return;
    }
    let value = crate::canvas::audio_row_fraction(chrome.clip, field).unwrap_or(0.0);
    draw_knob(scene, theme, knob, value, hot, false);

    // The name and the value, centred under the dial and stacked, each on its
    // own line — "descriptions under it", the way a channel-strip knob reads.
    let mut text_y = knob.bottom();
    let room = (cell.bottom() - text_y).max(0.0);
    let caption = crate::canvas::audio_row_caption(chrome.clip, field);
    if let Some(text) = labels.get(caption.as_ref()) {
        let line = text.height.min(room);
        if line > 0.0 {
            draw_text_clipped(
                scene,
                text,
                cell,
                cell.x + (cell.width - text.width) / 2.0,
                text_y,
                p.text_muted,
            );
            text_y += line;
        }
    }
    let shown = crate::canvas::audio_row_value_at(
        chrome.clip,
        field,
        chrome.sample_rate,
        chrome.route_label,
    );
    if let Some(text) = labels.get(&shown)
        && text_y + text.height <= cell.bottom() + 0.5
    {
        draw_text_clipped(
            scene,
            text,
            cell,
            cell.x + (cell.width - text.width) / 2.0,
            text_y,
            p.text,
        );
    }
}

/// How wide a drop-down's chevron is.
const CHEVRON_PX: f32 = 7.0;

/// One slider on the audio clip editor: a groove, and a bar over it that grows
/// from wherever that row's *neutral* is.
///
/// Growing from neutral rather than from the left is what makes a cut and a
/// boost read as opposite things: a fill that always started at the left edge
/// would draw a clip trimmed two decibels and one boosted twenty as the same
/// gesture by different amounts. See `canvas::audio_row_neutral`.
fn draw_audio_track(
    scene: &mut Scene,
    theme: &Theme,
    chrome: &AudioEditorChrome<'_>,
    field: crate::canvas::AudioField,
    track: Rect,
) {
    let p = &theme.palette;
    if track.is_empty() {
        return;
    }
    let radius = (track.height / 2.0).min(theme.metrics.corner_radius);
    fill_rect_rounded(scene, track, radius, p.panel_header);
    let Some(value) = crate::canvas::audio_row_fraction(chrome.clip, field) else {
        return;
    };
    let from = crate::canvas::audio_row_neutral(field).unwrap_or(0.0);
    let (low, high) = if from <= value {
        (from, value)
    } else {
        (value, from)
    };
    let fill = Rect::new(
        track.x + track.width * low,
        track.y,
        (track.width * (high - low)).max(0.0),
        track.height,
    )
    .intersection(&track);
    if !fill.is_empty() {
        fill_rect_rounded(scene, fill, radius, p.accent);
    }
    // The handle, so the value has a thing you can see yourself grabbing —
    // and so a value sitting exactly on its neutral is still visible.
    let handle = Rect::new(
        (track.x + track.width * value - 1.5).clamp(track.x, track.right() - 3.0),
        track.y,
        3.0,
        track.height,
    )
    .intersection(&track);
    fill_rect_rounded(scene, handle, 1.5, p.text);
}

/// One switch: a pill that lights up.
fn draw_audio_switch(scene: &mut Scene, theme: &Theme, track: Rect, on: bool) {
    let p = &theme.palette;
    if track.is_empty() {
        return;
    }
    // A pill at the right-hand end of the control column, not the whole of it:
    // a switch as wide as a slider reads as a slider.
    let width = (track.height * 2.0).min(track.width);
    let pill = Rect::new(track.right() - width, track.y, width, track.height);
    let radius = pill.height / 2.0;
    fill_rect_rounded(
        scene,
        pill,
        radius,
        if on { p.accent } else { p.panel_header },
    );
    let knob = (pill.height - 4.0).max(2.0);
    let x = if on {
        pill.right() - knob - 2.0
    } else {
        pill.x + 2.0
    };
    fill_rect_rounded(
        scene,
        Rect::new(x, pill.y + 2.0, knob, knob),
        knob / 2.0,
        if on { p.window } else { p.text_muted },
    );
}

/// The little downward wedge that says a field drops a list.
fn draw_chevron(scene: &mut Scene, field: Rect, colour: crate::theme::Color) {
    if field.width < CHEVRON_PX * 2.0 {
        return;
    }
    let x = field.right() - CHEVRON_PX - 4.0;
    let middle = field.y + field.height / 2.0;
    // Two short rules meeting in the middle, which is all a wedge is at this
    // size and is cheaper than a path.
    for step in 0..3 {
        let step = step as f32;
        fill_rect(
            scene,
            Rect::new(x + step, middle - 1.0 + step, 1.0, 1.0),
            colour,
        );
        fill_rect(
            scene,
            Rect::new(x + CHEVRON_PX - 1.0 - step, middle - 1.0 + step, 1.0, 1.0),
            colour,
        );
    }
}

/// The captions that never change, so they can be shaped once.
pub const SAVE: &str = "Save";

/// The word on a toast's Undo button.
pub const UNDO: &str = "Undo";
/// The two buttons on the confirm modal.
pub const CONFIRM_CANCEL: &str = "Cancel";

/// The word on a track's Monitor switch.
pub const MONITOR: &str = "Monitor";
pub const CONFIRM_REMOVE: &str = "Remove";
pub const SAVE_AS: &str = "Save as\u{2026}";

/// The strip across the top of a hosted plugin's own editor window: the
/// header's colour, and the preset bar on it — the same bar the studio's own
/// windows carry, drawn by the same code (`draw_preset_bar`), so a plugin's
/// presets are worked the way every other device's are.
pub fn draw_plugin_header(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    width: f32,
    view: &crate::canvas::PresetBarView,
    hover: Option<crate::canvas::PresetBarHit>,
) {
    fill_rect(
        scene,
        crate::layout::Rect::new(0.0, 0.0, width, crate::canvas::PLUGIN_HEADER_HEIGHT),
        theme.palette.panel_header,
    );
    let layout = crate::canvas::plugin_header_layout(width, view, &theme.metrics);
    draw_preset_bar(scene, theme, labels, &layout, view, hover);
}

/// The strip as pixels, `width` by `height` at `scale` — RGBA, row after
/// row — for the plugin's window to show. The window is not one of the
/// studio's, so there is no surface to draw it on: it is rendered here and
/// handed over (`fontelle_host::PluginWindow::set_header`).
///
/// Shapes its own four strings, so a caller cannot draw a bar with no words
/// on it by forgetting to.
#[allow(clippy::too_many_arguments)]
pub fn plugin_header_pixels(
    headless: &mut Headless,
    theme: &Theme,
    labels: &mut Labels,
    text: &mut crate::text::TextContext,
    view: &crate::canvas::PresetBarView,
    hover: Option<crate::canvas::PresetBarHit>,
    width: u32,
    height: u32,
    scale: f32,
) -> Result<Vec<u8>, RenderError> {
    for caption in [
        crate::canvas::preset_bar_name(view).as_str(),
        view.category.as_str(),
        SAVE,
        SAVE_AS,
    ] {
        labels.ensure(caption, &theme.font, text);
    }
    let scale = scale.max(0.25);
    let mut strip = Scene::new();
    draw_plugin_header(&mut strip, theme, labels, width as f32 / scale, view, hover);
    let mut scene = Scene::new();
    scene.append(&strip, Some(Affine::scale(f64::from(scale))));
    headless.render(&scene, width, height, theme.palette.panel_header)
}

/// The preset drop-down a plugin window's strip drops, as pixels the size of
/// its place in that window ([`PluginPresetMenu::pixel_rect`]) — RGBA, row
/// after row — for the window to put up over the plugin
/// (`fontelle_host::PluginWindow::show_overlay`). The studio's own menu,
/// drawn by the same code, with the row the pointer or the arrows are on
/// lit.
///
/// Shapes the captions of the rows on screen only: a bank of three thousand
/// patches is a menu of thirty rows at a time.
///
/// [`PluginPresetMenu::pixel_rect`]: crate::canvas::PluginPresetMenu::pixel_rect
pub fn plugin_menu_pixels(
    headless: &mut Headless,
    theme: &Theme,
    labels: &mut Labels,
    text: &mut crate::text::TextContext,
    menu: &crate::canvas::PluginPresetMenu,
) -> Result<Vec<u8>, RenderError> {
    let laid = &menu.menu;
    for (row, entry) in laid.rows.iter().zip(&laid.entries) {
        if !row.is_empty() {
            labels.ensure(&entry.label, &theme.font, text);
        }
    }
    let search = menu.search();
    let typed = !menu.query().is_empty();
    let search_text = if typed {
        format!("{}{}", menu.query(), crate::canvas::NAME_CARET)
    } else {
        "Type to search presets".to_string()
    };
    labels.ensure(&search_text, &theme.font, text);
    let p = theme.palette.solid();
    let m = &theme.metrics;
    let frame = menu.frame();
    let mut inner = Scene::new();
    // The ground under the search line and the list both.
    fill_rect_rounded(&mut inner, frame, m.corner_radius, p.border);
    fill_rect_rounded(
        &mut inner,
        frame.inset(1.0),
        m.corner_radius,
        p.panel_header,
    );
    draw_context_menu(&mut inner, theme, labels, Some(laid), None);
    // The search line, pinned over the list: a field, so it reads as
    // somewhere typing goes.
    if !search.is_empty() {
        let field = search.inset(3.0);
        fill_rect_rounded(&mut inner, field, m.corner_radius, p.window);
        stroke_rect_rounded(
            &mut inner,
            field,
            m.corner_radius,
            1.0,
            if typed { p.accent } else { p.border },
        );
        if let Some(caption) = labels_get(labels, &search_text) {
            draw_text_clipped(
                &mut inner,
                caption,
                field,
                field.x + 6.0,
                field.y + (field.height - caption.height) / 2.0,
                if typed { p.text } else { p.text_muted },
            );
        }
    }
    if let Some(row) = menu.hover().and_then(|index| laid.rows.get(index))
        && !row.is_empty()
    {
        fill_rect_rounded(&mut inner, *row, m.corner_radius, p.accent.with_alpha(0x38));
        stroke_rect_rounded(&mut inner, *row, m.corner_radius, 1.0, p.accent);
    }
    let (_, _, width, height) = menu.pixel_rect();
    let s = f64::from(menu.scale());
    let mut scene = Scene::new();
    scene.append(
        &inner,
        Some(Affine::scale(s) * Affine::translate((-f64::from(frame.x), -f64::from(frame.y)))),
    );
    headless.render(&scene, width, height, p.border)
}

/// The preset bar, across the right-hand end of an editor window's header
/// (`docs/flopsynth-plan.md` §P.7).
///
/// One drawing for every device, which is the whole of §P: what a device
/// contributes is its state, and the bar above it is the same bar.
///
/// A rectangle the layout left empty is skipped — the one rule that keeps what
/// is drawn and what can be pressed from being two lists that disagree.
pub fn draw_preset_bar(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    layout: &crate::canvas::PresetBarLayout,
    view: &crate::canvas::PresetBarView,
    hover: Option<crate::canvas::PresetBarHit>,
) {
    use crate::canvas::PresetBarHit;

    let p = &theme.palette;
    let m = &theme.metrics;
    if layout.frame.is_empty() {
        return;
    }

    // The two arrows: a chevron each, lying on their sides. Drawn rather than
    // typed, because "◀" is a glyph a system font may not have and a missing
    // glyph is a box where a button should be.
    for (rect, forwards) in [(layout.previous, false), (layout.next, true)] {
        if rect.is_empty() {
            continue;
        }
        let lit = hover
            == Some(match forwards {
                true => PresetBarHit::Next,
                false => PresetBarHit::Previous,
            });
        if lit {
            fill_rect_rounded(scene, rect, m.corner_radius, p.panel);
        }
        draw_side_chevron(scene, rect, forwards, p.text);
    }

    // The name: a field, because it drops a list — the same sunken-and-
    // outlined shape the instrument panel's name field has, for the same
    // reason (it is a thing you put something *in*).
    if !layout.name.is_empty() {
        fill_rect_rounded(scene, layout.name, m.corner_radius, p.window);
        stroke_rect_rounded(
            scene,
            layout.name,
            m.corner_radius,
            1.0,
            match hover == Some(PresetBarHit::Name) {
                true => p.accent,
                false => p.border,
            },
        );
        if let Some(text) = labels.get(&crate::canvas::preset_bar_name(view)) {
            draw_text_clipped(
                scene,
                text,
                // Short of the chevron, so a long name is elided by the field
                // rather than running under the wedge.
                Rect::new(
                    layout.name.x,
                    layout.name.y,
                    (layout.name.width - CHEVRON_PX - 8.0).max(0.0),
                    layout.name.height,
                ),
                layout.name.x + 6.0,
                layout.name.y + (layout.name.height - text.height) / 2.0,
                p.text,
            );
        }
        draw_chevron(scene, layout.name, p.text_muted);
    }

    // The category, muted: it says what kind of thing this is, and is not the
    // thing you came to read.
    if !layout.category.is_empty()
        && let Some(text) = labels.get(&view.category)
    {
        draw_text_clipped(
            scene,
            text,
            layout.category,
            layout.category.x + 2.0,
            layout.category.y + (layout.category.height - text.height) / 2.0,
            match hover == Some(PresetBarHit::Category) {
                true => p.text,
                false => p.text_muted,
            },
        );
    }

    if !layout.star.is_empty() {
        let icon = match view.favourite {
            true => crate::icon::Icon::StarFilled,
            false => crate::icon::Icon::Star,
        };
        draw_icon(
            scene,
            icon,
            layout.star.inset(STAR_INSET),
            match (view.favourite, hover == Some(PresetBarHit::Star)) {
                (true, _) => p.accent,
                (false, true) => p.text,
                (false, false) => p.text_muted,
            },
        );
    }

    // The two buttons. **Save is drawn even when it cannot write** — a factory
    // preset is read-only and hiding the button teaches nobody why.
    for (rect, caption, enabled, hit) in [
        (layout.save, SAVE, view.can_save, PresetBarHit::Save),
        (layout.save_as, SAVE_AS, true, PresetBarHit::SaveAs),
    ] {
        if rect.is_empty() {
            continue;
        }
        fill_rect_rounded(scene, rect, m.corner_radius, p.panel);
        if enabled && hover == Some(hit) {
            stroke_rect_rounded(scene, rect, m.corner_radius, 1.0, p.accent);
        }
        if let Some(text) = labels.get(caption) {
            draw_text_clipped(
                scene,
                text,
                rect,
                rect.x + (rect.width - text.width).max(0.0) / 2.0,
                rect.y + (rect.height - text.height) / 2.0,
                match enabled {
                    true => p.text,
                    false => p.text_muted,
                },
            );
        }
    }
}

/// A chevron lying on its side: `‹` or `›`.
///
/// The same two-rule construction [`draw_chevron`] uses, turned a quarter
/// turn, so the three wedges in this window are one shape at three angles
/// rather than three drawings.
fn draw_side_chevron(scene: &mut Scene, area: Rect, forwards: bool, colour: crate::theme::Color) {
    let middle_x = area.x + area.width / 2.0;
    let middle_y = area.y + area.height / 2.0;
    // The **apex** is at step 0 and the arms open away from it, so a wedge
    // that points right has its apex on the right: `x` walks *back* from the
    // apex as the arms spread. Drawn the other way round first, which put a
    // `>` on the button that means "the one before this".
    for step in 0..4 {
        let step = step as f32;
        let x = match forwards {
            true => middle_x + 2.0 - step,
            false => middle_x - 2.0 + step,
        };
        fill_rect(scene, Rect::new(x, middle_y - step, 1.0, 1.0), colour);
        fill_rect(scene, Rect::new(x, middle_y + step, 1.0, 1.0), colour);
    }
}

/// The preset bar in one editor window's header.
pub struct PresetBarChrome<'a> {
    pub layout: crate::canvas::PresetBarLayout,
    pub view: &'a crate::canvas::PresetBarView,
    pub hover: Option<crate::canvas::PresetBarHit>,
}

/// Which panel a floating editor window is drawing, and what it needs.
///
/// Flopsynth's chrome is the big variant — a layout, a view and the lists
/// the bridge draws from — and one is built per frame per window, which is
/// not a place a box would earn its allocation.
#[allow(clippy::large_enum_variant)]
pub enum EditorWindowChrome<'a> {
    Instrument(Option<InstrumentChrome<'a>>),
    /// **A vocal track's instrument** (`docs/vocal-plan.md` §2.5): the
    /// singer on a stage over cards of controls. Its own variant for the
    /// reason Flopsynth's is one — a stage with a portrait is not a grid.
    Singer(singer_panel::SingerChrome<'a>),
    /// **A soundfont channel's layers** (#64): a stack of cards with a
    /// picture each, then a page of the layer's samples.
    Suite(soundfont_suite::SuiteChrome<'a>),
    /// A channel with nothing to show, saying what it is waiting for — see
    /// [`no_instrument_text`].
    EmptyInstrument(&'a str),
    /// **Flopsynth**, which draws a picture of a signal path because that is
    /// what a synthesiser is (`docs/flopsynth-plan.md` §8). Its own variant
    /// rather than a flag on `Instrument`, for the reason `Effect` is one: the
    /// EQ's window and the knob grid are told apart here, and a third kind of
    /// instrument window is the same decision one more time.
    Flopsynth(FlopsynthChrome<'a>),
    /// **The pitch corrector**, which draws a picture of the note because
    /// that is what a corrector is (`docs/tune-plan.md` §7). Its own variant
    /// for the reason Flopsynth's is one: a window with a display across the
    /// top of it and a keyboard under that is not a grid of knobs, and a flag
    /// on `Insert` would be a branch inside every drawing routine rather than
    /// one here.
    Tune(TuneChrome<'a>),
    /// An EQ, which draws a curve because a curve is what an EQ is.
    Effect(EffectChrome),
    /// Every other effect: a grid of knobs read off its own parameter list —
    /// see `fontelle_app::effect_panel`. The same chrome the instrument panel
    /// uses, because a grid of knobs is a grid of knobs.
    Insert(InstrumentChrome<'a>),
    /// One audio clip's properties (TDD §15.1): its waveform, and the rows that
    /// change it.
    AudioClip(AudioEditorChrome<'a>),
    /// **The notepad**, which draws a page of words because that is what it
    /// is (`docs/effects-catalogue.md` §2.8). Its own variant for the reason
    /// the EQ's and the corrector's are: a sheet of monospace text under a
    /// row of page controls is not a grid of knobs, and it is painted in its
    /// own theme rather than the studio's.
    Notepad(NotepadChrome<'a>),
    /// **DisgustingBeat**, which draws the memory and the curves over it
    /// because that
    /// is what it is (`docs/disgusting-beat-plan.md` §7). Its own variant for the
    /// reason the corrector's is: a canopy of waveform over four grids with a
    /// column of scene chips beside them is not a grid of knobs.
    DisgustingBeat(DisgustingBeatChrome<'a>),
    /// **Analyze Musically** (`docs/analyze-musically-plan.md` §3.1):
    /// Flopsynth's bridge with the note lane as the instrument on its canopy.
    Analyze(AnalyzeChrome<'a>),
}

/// What DisgustingBeat's window draws.
pub struct DisgustingBeatChrome<'a> {
    pub layout: crate::canvas::DisgustingBeatLayout,
    pub view: &'a crate::canvas::DisgustingBeatView,
    /// Which scene chip is being typed into, so it can carry a caret.
    pub renaming: Option<usize>,
    /// What the pointer is over.
    pub hover: Option<crate::canvas::DisgustingBeatHit>,
}

/// What the notepad's window draws.
///
/// Everything measured is worked out by the window and handed over: this
/// crate's renderer is a pure function of what it is given, and the pad's
/// grid — where the rows break, where the caret is — is arithmetic the canvas
/// already did (`canvas::notepad`).
pub struct NotepadChrome<'a> {
    pub layout: crate::canvas::NotepadLayout,
    pub view: &'a crate::canvas::NotepadView,
    /// The palette this pad's theme is painted in.
    pub ink: crate::theme::NotepadInk,
    /// How the showing page's text broke into lines.
    pub rows: &'a [crate::canvas::NotepadRow],
    /// The first of them on screen.
    pub scroll: usize,
    /// How big the words are, in pixels — the size every row was shaped at.
    pub text_px: f32,
    /// Where the caret is, as a byte index into the page, when the pad has
    /// the keyboard. `None` before anybody has clicked into it.
    pub caret: Option<usize>,
    /// Whether the caret is in its **on** half. A caret that does not blink
    /// is easy to mistake for a character.
    pub caret_on: bool,
    /// The selection, as byte indices into the page.
    pub selection: Option<(usize, usize)>,
    /// Which control the pointer is over.
    pub hover: Option<crate::canvas::NotepadHit>,
}

/// What the audio clip editor draws.
pub struct AudioEditorChrome<'a> {
    pub layout: crate::canvas::AudioEditorLayout,
    pub clip: &'a fontelle_types::AudioClipData,
    /// The waveform strip across the top — the **same** summary the block on
    /// the arrangement draws, so the two pictures cannot disagree.
    pub preview: &'a crate::document::AudioPreview,
    pub sample_rate: u32,
    /// What the clip's mixer track is **called**, worked out where the route
    /// names are rather than in the drawing code — the same arrangement
    /// `MixerChrome::output_label` has, and for the same reason: a canvas may
    /// not see a `Project` (INVARIANT 2).
    pub route_label: &'a str,
    pub hover: Option<crate::canvas::AudioField>,
    /// The filter block being carried by its grip (#63), drawn lifted.
    pub carried: Option<u32>,
    /// Where it would land if let go: a line across the panel at this y.
    pub drop_line: Option<f32>,
}

/// The right-click menu (see [`crate::canvas::context_menu_layout`]).
///
/// Its own function taking the menu rather than a chrome, because two surfaces
/// draw one: the studio's window and the instrument editor's, which is where a
/// right-clicked knob opens one.
pub fn draw_context_menu(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    menu: Option<&crate::canvas::ContextMenu>,
    // The name prompt's field, when this menu is one. Drawn **over the first
    // row**, which is the row that used to be the prompt's caption with a
    // block character stuck on the end.
    field: Option<&TextFieldChrome>,
) {
    let Some(menu) = menu else { return };
    if menu.frame.is_empty() {
        return;
    }
    // Drawn over other content: solid grounds (`Palette::solid`).
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    // A border against the panel's own ground, for the reason `draw_lane_menu`
    // gives: it reads as "in front of" without needing a blur.
    fill_rect_rounded(scene, menu.frame, m.corner_radius, p.border);
    fill_rect_rounded(
        scene,
        menu.frame.inset(1.0),
        m.corner_radius,
        p.panel_header,
    );
    // A menu laid out in columns has a rule between them, so the eye reads
    // three lists rather than one wide one; a menu that scrolls has a thumb,
    // so the wheel is something you know to reach for.
    for column in 0..menu.columns() {
        fill_rect(scene, menu.column_rule(column), p.border);
    }
    let thumb = menu.scrollbar();
    if !thumb.is_empty() {
        fill_rect_rounded(
            scene,
            thumb,
            thumb.width / 2.0,
            p.text_muted.with_alpha(0xa0),
        );
    }

    // Rows slide in and out at the menu's edges: clipped to its room, so
    // one partly in sight is part of a row, not a row drawn over the frame.
    let room = menu.room();
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            room.x as f64,
            room.y as f64,
            room.right() as f64,
            room.bottom() as f64,
        ),
    );
    for (index, (row, entry)) in menu.rows.iter().zip(menu.entries.iter()).enumerate() {
        if row.is_empty() {
            continue;
        }
        // A favourite is **lit**: a wash of the accent under the whole row,
        // so it is the most visible thing in the list wherever it appears —
        // in the favourites section and again in the full list below.
        if entry.is_favorite() {
            fill_rect_rounded(
                scene,
                *row,
                m.corner_radius,
                p.accent.with_alpha(FAVORITE_WASH),
            );
        }
        if entry.separator && row.y > menu.frame.y + 1.0 {
            fill_rect(
                scene,
                Rect::new(row.x, row.y, row.width, m.border_width.max(1.0)),
                p.border,
            );
        }
        // The star, at the row's right end, on rows that can have one. Lit in
        // the accent when it is a favourite; a quiet outline when it is not,
        // which says "this could be" without shouting on every row.
        let star = menu.star_rect(index);
        if !star.is_empty() {
            let (icon, ink) = if entry.is_favorite() {
                (crate::icon::Icon::StarFilled, p.accent)
            } else {
                (crate::icon::Icon::Star, p.text_muted)
            };
            draw_icon(scene, icon, star.inset(STAR_INSET), ink);
        }
        // **The first row of a name prompt is the field.** It was already the
        // row that held what you had typed; it is now a box you can see it in.
        if index == 0
            && let Some(field) = field
        {
            draw_text_field(scene, theme, labels, row.inset(2.0), field);
            continue;
        }
        let Some(text) = labels_get(labels, &entry.label) else {
            continue;
        };
        // The row's picture, when it has one: one cycle in the row's ink.
        if let Some(shape) = &entry.thumbnail {
            let thumb = menu.thumbnail_rect(index);
            if !thumb.is_empty() {
                let points = crate::canvas::thumbnail_points(thumb, shape);
                stroke_polyline(
                    scene,
                    &points,
                    thumb,
                    1.2,
                    if entry.enabled { p.accent } else { p.border },
                );
            }
        }
        // Or its colour, when it names one.
        if let Some(colour) = entry.swatch {
            let swatch = menu.thumbnail_rect(index);
            if !swatch.is_empty() {
                fill_rect_rounded(scene, swatch.inset(1.0), 3.0, Color(colour));
            }
        }
        // The caption stops where the star starts, rather than running under
        // it.
        let caption = Rect::new(row.x, row.y, (row.width - star.width).max(0.0), row.height);
        draw_text_clipped(
            scene,
            text,
            caption,
            menu.label_x(index),
            row.y + (row.height - text.height) / 2.0,
            // A greyed entry — a section's heading, or a row that says why
            // something is not there — in the secondary text colour: there,
            // not for pressing, and **readable**. It was the border's ink,
            // which on a dark ground read as nothing at all (*"the section
            // headings are nearly invisible"*).
            if entry.enabled { p.text } else { p.text_muted },
        );
    }
    scene.pop_layer();
}

/// What a text field needs drawn, beyond the string itself.
///
/// The **pixel** offsets are here rather than worked out below, because
/// placing a caret means measuring the text in front of it and only the layer
/// that shapes text can do that (INVARIANT 2). The window measures; this
/// paints.
#[derive(Debug, Clone)]
pub struct TextFieldChrome {
    /// **Owned**, not borrowed: the window builds this while it still holds
    /// itself immutably and then hands it to a draw that needs the scene
    /// mutably. A short string cloned once a frame, only while something is
    /// being typed into, is not a cost worth a lifetime for.
    pub entry: crate::canvas::TextEntry,
    /// How far along the text the caret sits, in points from the text's left.
    pub caret_x: f32,
    /// And the two ends of the selection, when there is one.
    pub selection: Option<(f32, f32)>,
    /// What the field says when it is empty — the prompt, greyed.
    pub placeholder: &'static str,
    /// Whether the caret is in its **on** half. A caret that does not blink
    /// is easy to mistake for a character; one that blinks is unmistakably a
    /// cursor, and it is the cheapest way to say "type here".
    pub caret_on: bool,
}

/// How far the text sits in from the field's own edge.
const FIELD_INSET: f32 = 6.0;
/// How wide the caret is drawn. Two, not one: a single point disappears
/// against text at this size on a high-density screen.
const CARET_WIDTH: f32 = 2.0;

/// **A box you can obviously type in.**
///
/// > *"it doesn't look like a input field it's just text on a background
/// > making it look like it's a label and not somewhere you can type."*
///
/// Exactly so, and the fix is the three things a field has that a label does
/// not: a **recess** it is sunk into, so the eye reads a hole rather than a
/// caption; a **lit border** while it has the keyboard, so it is obvious which
/// box the typing is going into; and a **caret**, which is the only thing that
/// says where the next character will land.
pub fn draw_text_field(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    rect: Rect,
    field: &TextFieldChrome,
) {
    if rect.is_empty() {
        return;
    }
    let p = &theme.palette;
    let m = &theme.metrics;
    // The recess: darker than the panel it sits on, which is what makes it
    // read as somewhere text goes in rather than somewhere text comes out.
    fill_rect_rounded(scene, rect, m.corner_radius, p.window.with_alpha(0xd0));
    stroke_rect_rounded(
        scene,
        rect,
        m.corner_radius,
        1.0,
        // Lit while it has the keyboard. This is the same signal the focused
        // pane's edge gives, in the same ink, so the two read as one idea.
        if field.caret_on || field.selection.is_some() {
            p.accent.with_alpha(0xd0)
        } else {
            p.accent.with_alpha(0x70)
        },
    );

    let text_x = rect.x + FIELD_INSET;
    let entry = &field.entry;

    // The selection, under the text: a wash rather than an inversion, so the
    // characters keep the colour they had and stay legible.
    if let Some((from, to)) = field.selection {
        let band = Rect::new(
            text_x + from.min(to),
            rect.y + 3.0,
            (to - from).abs().max(1.0),
            (rect.height - 6.0).max(1.0),
        )
        .intersection(&rect);
        if !band.is_empty() {
            fill_rect_rounded(scene, band, 2.0, p.accent.with_alpha(0x55));
        }
    }

    // The text, or the prompt when there is none.
    let (caption, ink) = if entry.is_empty() {
        (field.placeholder, p.text_muted)
    } else {
        (entry.text(), p.text)
    };
    if let Some(shaped) = labels_get(labels, caption) {
        draw_text_clipped(
            scene,
            shaped,
            rect.inset(2.0),
            text_x,
            rect.y + (rect.height - shaped.height) / 2.0,
            ink,
        );
    }

    // The caret, last and over everything. Only on its **on** half, and never
    // while there is a selection — a caret inside a highlighted range is two
    // answers to "where does the next character go".
    if field.caret_on && field.selection.is_none() {
        let caret = Rect::new(
            text_x + field.caret_x,
            rect.y + 3.0,
            CARET_WIDTH,
            (rect.height - 6.0).max(1.0),
        )
        .intersection(&rect);
        if !caret.is_empty() {
            fill_rect(scene, caret, p.accent);
        }
    }
}

/// How strong the accent wash under a favourite row is. Enough to read as
/// highlighted against the menu's ground; not so much that the caption on it
/// loses contrast.
const FAVORITE_WASH: u8 = 0x38;

/// How far the star sits in from its own box, so it does not touch the row's
/// edge or the rule above it.
const STAR_INSET: f32 = 4.0;

fn draw_tooltip(scene: &mut Scene, theme: &Theme, chrome: &Chrome<'_>) {
    let Some((caption, rect)) = chrome.tooltip else {
        return;
    };
    if rect.is_empty() {
        return;
    }
    let Some(text) = labels_get(chrome.labels, caption) else {
        return;
    };
    // Drawn over other content: solid grounds (`Palette::solid`).
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    // Its own outline, because it floats over whatever is underneath: without
    // one a tip over a panel reads as a hole in the panel.
    fill_rect_rounded(scene, rect, m.corner_radius, p.border);
    fill_rect_rounded(scene, rect.inset(1.0), m.corner_radius, p.panel_header);
    draw_text_clipped(
        scene,
        text,
        rect,
        rect.x + crate::tooltip::TOOLTIP_PAD,
        rect.y + (rect.height - text.height) / 2.0,
        p.text,
    );
}

/// What the pointer is carrying, and what would happen if it let go.
///
/// Two things are drawn, and they are two different claims:
///
/// - **The mark**, over whatever would change — the channel row that would
///   take the sound, the band a new channel would appear in, the row at the
///   foot of the arrangement a clip would be made on. In the accent, because
///   the accent is what this window uses for "this one".
/// - **The chip**, under the pointer, saying what is in hand and what would
///   become of it. Outlined in the warning ink when the answer is *nothing*:
///   a gesture that will not work has to look different **before** the button
///   comes up, which is the whole of the report this exists for.
///
/// The warning ink is [`crate::theme::Palette::meter_peak`] rather than a
/// colour of its own. It is the palette's one "something is wrong here" hue —
/// a clipping meter, the limiter's read-out — and a refused drop is the same
/// sentence said about a gesture. A new field would mean a theme format
/// version, for a border.
pub fn draw_carry(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &CarryChrome<'_>) {
    // Drawn over other content: solid, whatever the theme's panels are.
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    let target = &chrome.target;

    // The mark first, so the chip is over it rather than under it.
    if let Some(rect) = target.mark()
        && !rect.is_empty()
    {
        fill_rect_rounded(scene, rect, m.corner_radius, p.accent.with_alpha(0x33));
        stroke_rect_rounded(scene, rect.inset(0.75), m.corner_radius, 1.5, p.accent);
    }
    // A clip lands at one tick on that row, and the row is the whole width of
    // the grid — so without this the mark would say "somewhere along here".
    if let crate::canvas::CarryTarget::Clip { row, at, .. } = target
        && !row.is_empty()
    {
        let caret = Rect::new(at - 1.0, row.y, 2.0, row.height).intersection(row);
        fill_rect(scene, caret, p.accent);
    }
    // A new channel goes on the end of the list; the plus says "another one"
    // rather than "this one".
    if let crate::canvas::CarryTarget::NewChannel { rect } = target
        && rect.height >= 12.0
    {
        let side = rect.height.min(16.0);
        draw_icon(
            scene,
            crate::icon::Icon::Plus,
            Rect::new(
                rect.x + 4.0,
                rect.y + (rect.height - side) / 2.0,
                side,
                side,
            ),
            p.accent,
        );
    }

    // The chip. Sized to its own words, so a long file name is readable and a
    // short one is not padded out into a banner.
    let label = labels.get(chrome.label);
    let note = (!chrome.note.is_empty())
        .then(|| labels.get_small(chrome.note))
        .flatten();
    let width = label
        .map_or(0.0, |text| text.width)
        .max(note.map_or(0.0, |text| text.width));
    let height = label.map_or(0.0, |text| text.height)
        + note.map_or(0.0, |text| text.height + CARRY_LINE_GAP);
    // Capped, and the words clipped inside it: a sample called
    // `Doll_Break_120_PL_FINAL_v3.wav` is a real file name, and a chip too
    // wide for the window is a chip `carry_chip` refuses to place — which
    // would take the whole gesture's feedback away over a long name.
    let width = width.min((chrome.bounds.width * 0.4).max(CARRY_MIN_W));
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let size = (
        width + crate::canvas::CARRY_PAD * 2.0,
        height + crate::canvas::CARRY_PAD * 2.0,
    );
    let chip = if chrome.lifted {
        crate::canvas::carry_chip_lifted(size, chrome.at, chrome.bounds)
    } else {
        crate::canvas::carry_chip(size, chrome.at, chrome.bounds)
    };
    if chip.is_empty() {
        return;
    }
    let edge = if target.refuses() {
        p.meter_peak
    } else if target.lands() {
        p.accent
    } else {
        // Back over the list it came from: nothing is wrong and nothing is
        // promised.
        p.border
    };
    fill_rect_rounded(scene, chip, m.corner_radius, edge);
    fill_rect_rounded(scene, chip.inset(1.5), m.corner_radius, p.panel_header);
    let mut y = chip.y + crate::canvas::CARRY_PAD;
    if let Some(text) = label {
        draw_text_clipped(
            scene,
            text,
            chip,
            chip.x + crate::canvas::CARRY_PAD,
            y,
            if target.refuses() {
                p.text_muted
            } else {
                p.text
            },
        );
        y += text.height + CARRY_LINE_GAP;
    }
    if let Some(text) = note {
        draw_text_clipped(
            scene,
            text,
            chip,
            chip.x + crate::canvas::CARRY_PAD,
            y,
            if target.refuses() {
                p.meter_peak
            } else {
                p.text_muted
            },
        );
    }
}

/// Between the chip's two lines.
const CARRY_LINE_GAP: f32 = 2.0;

/// The narrowest the chip is allowed to be squeezed to on a small window.
const CARRY_MIN_W: f32 = 80.0;

/// The transport bar (item 7 of `docs/first-usable-plan.md`).
///
/// Drawn whether or not there is an engine behind it — a window that changes
/// shape when the sound card goes away is worse than one that says so — but
/// everything in it is muted and the playhead is absent when `view.available`
/// is false.
pub fn draw_transport_bar(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &TransportChrome<'_>,
    picture: Option<Section<'_>>,
) {
    let l = &chrome.layout;
    let view = &chrome.view;
    let p = &theme.palette;
    let m = &theme.metrics;

    if l.bar.is_empty() {
        return;
    }

    let bar = rounded(l.bar, m.corner_radius);
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        p.panel_header.to_peniko(),
        None,
        &bar,
    );
    draw_backdrop_rounded(scene, l.bar, m.corner_radius, picture);
    if m.border_width > 0.0 {
        scene.stroke(
            &Stroke::new(m.border_width as f64),
            Affine::IDENTITY,
            p.border.to_peniko(),
            None,
            &bar,
        );
    }

    // A control nobody can use is drawn in the muted ink, which is the same
    // signal a disabled control gives everywhere else.
    let ink = if view.available { p.text } else { p.text_muted };

    for (rect, what) in [
        (l.play, TransportHit::Play),
        (l.stop, TransportHit::Stop),
        (l.loop_toggle, TransportHit::ToggleLoop),
        (l.record, TransportHit::ToggleRecord),
        (l.metronome, TransportHit::ToggleMetronome),
    ] {
        if rect.is_empty() {
            continue;
        }
        if chrome.hover == Some(what) && view.available {
            scene.fill(
                Fill::NonZero,
                Affine::IDENTITY,
                p.border.to_peniko(),
                None,
                &rounded(rect, m.corner_radius),
            );
        }
        // Lit when the thing it controls is on: play while rolling, the loop
        // button while looping. Recording takes the peak colour, because it is
        // the one transport state with a consequence on disk.
        let colour = match what {
            TransportHit::Play if view.recording => p.meter_peak,
            TransportHit::Play if view.playing => p.accent,
            TransportHit::ToggleLoop if view.looping => p.accent,
            // Armed takes the peak ink — it is the one transport state with a
            // consequence on disk, and the one worth not pressing by accident.
            TransportHit::ToggleRecord if view.armed => p.meter_peak,
            TransportHit::ToggleMetronome if view.metronome => p.accent,
            _ => ink,
        };
        let glyph = rect.inset(rect.height * 0.28);
        match what {
            // Drawn from the icon set rather than by hand here, so the play
            // triangle on the bar and the one anywhere else are one shape.
            TransportHit::Play => draw_icon(scene, crate::icon::Icon::Play, glyph, colour),
            TransportHit::Stop => draw_icon(scene, crate::icon::Icon::Stop, glyph, colour),
            TransportHit::ToggleLoop => draw_icon(scene, crate::icon::Icon::Loop, glyph, colour),
            TransportHit::ToggleRecord => {
                draw_icon(scene, crate::icon::Icon::Record, glyph, colour)
            }
            TransportHit::ToggleMetronome => {
                draw_icon(scene, crate::icon::Icon::Metronome, glyph, colour)
            }
            // Neither the ruler nor any of the document's boxes is a glyph
            // button, and each is drawn by its own code below.
            TransportHit::Scrub(_)
            | TransportHit::Tempo
            | TransportHit::Signature
            | TransportHit::Mode
            | TransportHit::Help
            | TransportHit::Share => {}
        }
    }

    // Share: at the bar's right end, beside the meter, drawn at full ink —
    // unlike the `?` it is a way somewhere, not a hint.
    if !l.share.is_empty() {
        let hot = chrome.hover == Some(TransportHit::Share) && view.available;
        if hot {
            fill_rect_rounded(scene, l.share, m.corner_radius, p.border);
        }
        draw_icon(
            scene,
            crate::icon::Icon::People,
            l.share.inset(l.share.height * 0.24),
            ink,
        );
    }

    // The `?`: a glyph button like the five on the left, drawn quieter — it
    // is a hint, not a transport control — until the pointer is on it.
    if !l.help.is_empty() {
        let hot = chrome.hover == Some(TransportHit::Help) && view.available;
        if hot {
            fill_rect_rounded(scene, l.help, m.corner_radius, p.border);
        }
        draw_icon(
            scene,
            crate::icon::Icon::Help,
            l.help.inset(l.help.height * 0.28),
            if hot { p.text } else { p.text_muted },
        );
    }

    draw_text(
        scene,
        chrome.readout,
        l.readout.x,
        l.readout.y + (l.readout.height - chrome.readout.height) / 2.0,
        ink,
    );

    // The two document boxes. Framed **always**, not only on hover: the last
    // time a read-out here was drawn as a bare word between two buttons, it
    // was reported as a missing feature rather than as a control nobody could
    // see (see the snap chip, and the lane chip before it).
    // The mode chip is the third box: it says what a press of play will do,
    // and it is lit in the accent while it says "Clip", because a transport
    // that plays one part of a song is a state worth noticing.
    for (rect, text, what) in [
        (l.tempo, chrome.tempo, TransportHit::Tempo),
        (l.signature, chrome.signature, TransportHit::Signature),
        (l.mode, chrome.mode, TransportHit::Mode),
    ] {
        if rect.is_empty() {
            continue;
        }
        let box_rect = rect.inset(2.0);
        // While a tempo is being typed the box **is** a field — the recess,
        // the lit edge, the caret — so there is no doubt where the keys go.
        if what == TransportHit::Tempo
            && let Some(field) = &chrome.tempo_field
        {
            draw_text_field(scene, theme, labels, box_rect, field);
            continue;
        }
        let clip_mode = what == TransportHit::Mode && chrome.clip_mode;
        fill_rect_rounded(
            scene,
            box_rect,
            m.corner_radius,
            if clip_mode { p.accent } else { p.window },
        );
        scene.stroke(
            &Stroke::new(m.border_width as f64),
            Affine::IDENTITY,
            if chrome.hover == Some(what) && view.available {
                p.accent.to_peniko()
            } else {
                p.border.to_peniko()
            },
            None,
            &rounded(box_rect, m.corner_radius),
        );
        draw_text_clipped(
            scene,
            text,
            box_rect,
            box_rect.x + ((box_rect.width - text.width) / 2.0).max(2.0),
            box_rect.y + (box_rect.height - text.height) / 2.0,
            if clip_mode { p.panel } else { ink },
        );
    }

    draw_ruler(scene, theme, l.ruler, view, chrome.marker_sample);
    draw_meter(scene, theme, l.meter, view, &chrome.meters);
}

/// The mixer: a fader, a pan, two switches and a meter per track (TDD §13).
/// The EQ editor: a grid, the curve, and a handle per band.
/// The frequencies the EQ's grid is drawn at, and what each line says.
///
/// The ones people name out loud. Labelled, unlike the first draft: a curve
/// over an unlabelled grid says a band is "somewhere around there", and
/// "somewhere around there" is not a decision anybody can repeat.
const EQ_GRID_HZ: [(f32, &str); 6] = [
    (50.0, "50"),
    (100.0, "100"),
    (500.0, "500"),
    (1_000.0, "1k"),
    (5_000.0, "5k"),
    (10_000.0, "10k"),
];

/// Every caption the axis needs shaped, so the window that owns the font cache
/// can prepare them without knowing how the grid is drawn.
pub const EQ_AXIS_CAPTIONS: [&str; 9] = ["50", "100", "500", "1k", "5k", "10k", "+12", "0", "-12"];

fn draw_effect(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &EffectChrome) {
    use crate::canvas::{EQ_MAX_DB, EqField, eq_x_of_freq, eq_y_of_gain};
    let p = &theme.palette;
    let m = &theme.metrics;
    let area = chrome.layout.curve;
    if area.is_empty() {
        return;
    }

    fill_rect(scene, area, p.panel);

    // The decade lines, with their frequencies along the bottom.
    for (hz, caption) in EQ_GRID_HZ {
        let x = eq_x_of_freq(area, hz);
        fill_rect(
            scene,
            Rect::new(x, area.y, m.border_width.max(1.0), area.height),
            p.grid_line,
        );
        if let Some(text) = labels_get(labels, caption) {
            draw_text_clipped(
                scene,
                text,
                area,
                x + 3.0,
                area.bottom() - text.height - 2.0,
                p.text_muted,
            );
        }
    }
    // And the dB lines, with 0 picked out — it is the one a curve is read
    // against, and a grid where every line looks the same has no datum.
    for (db, caption) in [
        (EQ_MAX_DB / 2.0, "+12"),
        (0.0, "0"),
        (-EQ_MAX_DB / 2.0, "-12"),
    ] {
        let y = eq_y_of_gain(area, db);
        fill_rect(
            scene,
            Rect::new(area.x, y, area.width, m.border_width.max(1.0)),
            if db == 0.0 {
                p.grid_line_strong
            } else {
                p.grid_line
            },
        );
        if let Some(text) = labels_get(labels, caption) {
            draw_text_clipped(scene, text, area, area.x + 3.0, y + 1.0, p.text_muted);
        }
    }

    let ink = if chrome.bypassed {
        p.text_muted
    } else {
        p.accent
    };

    // The analyser, **behind everything**: it is what the curve is drawn
    // against, so a band's shape has to read on top of it rather than under
    // it. Filled to the floor of the plot rather than to the zero line the
    // curve fills to — a spectrum is a level and the curve is a gain, and the
    // two do not share a datum.
    if chrome.spectrum.len() > 1 {
        let floor = area.bottom() as f64;
        let mut fill = BezPath::new();
        fill.move_to((chrome.spectrum[0].0 as f64, floor));
        for (x, y) in &chrome.spectrum {
            fill.line_to((*x as f64, *y as f64));
        }
        fill.line_to((chrome.spectrum[chrome.spectrum.len() - 1].0 as f64, floor));
        fill.close_path();
        scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            // The panel's own text colour at low alpha rather than the
            // accent: the accent is the *curve*, and two shapes in one ink
            // over each other is a picture with nothing to read.
            Color([p.text.0[0], p.text.0[1], p.text.0[2], 44]).to_peniko(),
            None,
            &fill,
        );
        let mut path = BezPath::new();
        path.move_to((chrome.spectrum[0].0 as f64, chrome.spectrum[0].1 as f64));
        for (x, y) in &chrome.spectrum[1..] {
            path.line_to((*x as f64, *y as f64));
        }
        scene.stroke(
            &Stroke::new(1.0),
            Affine::IDENTITY,
            Color([p.text.0[0], p.text.0[1], p.text.0[2], 0x88]).to_peniko(),
            None,
            &path,
        );
    }

    // The band in hand, behind the sum and fainter: what every parametric EQ
    // shows, so a cut can be seen against the shape it is being made in.
    if chrome.band_curve.len() > 1 {
        let mut path = BezPath::new();
        path.move_to((chrome.band_curve[0].0 as f64, chrome.band_curve[0].1 as f64));
        for (x, y) in &chrome.band_curve[1..] {
            path.line_to((*x as f64, *y as f64));
        }
        scene.stroke(
            &Stroke::new(1.0),
            Affine::IDENTITY,
            p.text_muted.to_peniko(),
            None,
            &path,
        );
    }

    // The curve itself, filled back to the zero line so it reads as a shape
    // rather than as a wire. Drawn even when the EQ is bypassed, greyed rather
    // than hidden: what a bypassed effect is *set to* is what you are deciding
    // whether to switch back in.
    if chrome.curve.len() > 1 {
        let zero = eq_y_of_gain(area, 0.0) as f64;
        let mut fill = BezPath::new();
        fill.move_to((chrome.curve[0].0 as f64, zero));
        for (x, y) in &chrome.curve {
            fill.line_to((*x as f64, *y as f64));
        }
        fill.line_to((chrome.curve[chrome.curve.len() - 1].0 as f64, zero));
        fill.close_path();
        scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            Color([ink.0[0], ink.0[1], ink.0[2], 56]).to_peniko(),
            None,
            &fill,
        );

        let mut path = BezPath::new();
        path.move_to((chrome.curve[0].0 as f64, chrome.curve[0].1 as f64));
        for (x, y) in &chrome.curve[1..] {
            path.line_to((*x as f64, *y as f64));
        }
        scene.stroke(
            &Stroke::new(2.0),
            Affine::IDENTITY,
            ink.to_peniko(),
            None,
            &path,
        );
    }

    for handle in &chrome.layout.handles {
        let selected = chrome.layout.selected == handle.band;
        let lit =
            selected || chrome.active == Some(handle.band) || chrome.hover == Some(handle.band);
        fill_rect_rounded(
            scene,
            handle.rect,
            handle.rect.width / 2.0,
            if lit { p.accent } else { p.note },
        );
        scene.stroke(
            &Stroke::new(m.border_width as f64),
            Affine::IDENTITY,
            if selected { p.text } else { p.border }.to_peniko(),
            None,
            &RoundedRect::from_rect(
                KRect::new(
                    handle.rect.x as f64,
                    handle.rect.y as f64,
                    handle.rect.right() as f64,
                    handle.rect.bottom() as f64,
                ),
                handle.rect.width as f64 / 2.0,
            ),
        );
        // The band's number on its handle, which is what ties it to the chip
        // below and to `band3.gain` in an automation lane's name.
        if let Some(text) = labels_get(labels, &(handle.band + 1).to_string()) {
            draw_text_clipped(
                scene,
                text,
                handle.rect,
                handle.rect.x + (handle.rect.width - text.width) / 2.0,
                handle.rect.y + (handle.rect.height - text.height) / 2.0,
                p.panel,
            );
        }
    }

    // The eight chips. A fresh EQ has every band switched off and therefore no
    // handles at all, and this row is what makes that state usable: the bands
    // are visibly there, and clicking one switches it on.
    for (index, chip) in &chrome.layout.bands {
        if chip.is_empty() {
            continue;
        }
        let band = chrome.config.bands[*index];
        let selected = chrome.layout.selected == *index;
        fill_rect_rounded(
            scene,
            *chip,
            m.corner_radius * 0.5,
            if band.enabled { p.accent } else { p.panel },
        );
        stroke_rect_rounded(
            scene,
            chip.inset(0.5),
            m.corner_radius * 0.5,
            m.border_width.max(1.0),
            if selected { p.text } else { p.border },
        );
        if let Some(text) = labels_get(labels, &(index + 1).to_string()) {
            draw_text_clipped(
                scene,
                text,
                *chip,
                chip.x + (chip.width - text.width) / 2.0,
                chip.y + (chip.height - text.height) / 2.0,
                if band.enabled { p.panel } else { p.text_muted },
            );
        }
    }

    // And the selected band's controls: type, frequency, gain, Q, which part
    // of the stereo image it works on, solo, off — and the effect's wet/dry.
    for (field, rect) in &chrome.layout.fields {
        if rect.is_empty() {
            continue;
        }
        let band = chrome.config.bands[chrome.layout.selected];
        let on = match field {
            EqField::Solo => band.solo,
            EqField::Delete => !band.enabled,
            _ => false,
        };
        let lit = chrome.hover_field == Some(*field);
        fill_rect_rounded(
            scene,
            *rect,
            m.corner_radius * 0.5,
            if on {
                p.accent
            } else if lit {
                p.border
            } else {
                p.panel
            },
        );
        let caption =
            crate::canvas::eq_field_caption(*field, &chrome.config, chrome.layout.selected);
        if let Some(text) = labels_get(labels, &caption) {
            draw_text_clipped(
                scene,
                text,
                *rect,
                rect.x + (rect.width - text.width).max(0.0) / 2.0,
                rect.y + (rect.height - text.height) / 2.0,
                if on {
                    p.panel
                } else if band.enabled {
                    p.text
                } else {
                    p.text_muted
                },
            );
        }
    }
}

/// How wide the bar that says where a carried strip will land is.
const GAP_MARK: f32 = 3.0;

fn draw_mixer(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &MixerChrome<'_>) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let l = &chrome.layout;

    for layout in l.strips.iter().chain(l.master.iter()) {
        let Some(strip) = chrome.strips.get(layout.index) else {
            continue;
        };
        let peaks = chrome.peaks.get(layout.index).copied().unwrap_or([0.0; 2]);
        draw_mixer_strip(scene, theme, labels, chrome, layout, strip, peaks);
    }

    // A strip being carried: the one in hand veiled, and a bar on the side
    // of the strip it will land beside — left when it is going left.
    if let Some((from, to)) = chrome.moving_strip {
        if let Some(carried) = l.strips.iter().find(|s| s.index == from) {
            fill_rect_rounded(
                scene,
                carried.frame,
                m.corner_radius,
                p.window.with_alpha(0x90),
            );
        }
        if to != from
            && let Some(target) = l.strips.iter().find(|s| s.index == to)
        {
            let x = if to < from {
                target.frame.x - GAP_MARK / 2.0
            } else {
                target.frame.right() - GAP_MARK / 2.0
            };
            fill_rect_rounded(
                scene,
                Rect::new(x, target.frame.y, GAP_MARK, target.frame.height),
                GAP_MARK / 2.0,
                p.accent,
            );
        }
    }

    // The `+` past the last strip. *"then the plus button moves to the next
    // empty space so you can just add as many new tracks as you want within
    // the mixer itself"* — so it is drawn as an empty column waiting to be
    // filled rather than as a button sitting on the background.
    if !l.add_track.is_empty() {
        let lit = chrome.hover == Some(crate::canvas::MixerHit::AddTrack);
        fill_rect_rounded(
            scene,
            l.add_track,
            m.corner_radius,
            if lit { p.panel_header } else { p.panel },
        );
        stroke_rect_rounded(
            scene,
            l.add_track.inset(0.5),
            m.corner_radius,
            m.border_width.max(1.0),
            p.border,
        );
        if let Some(text) = labels_get(labels, ADD_TRACK) {
            draw_text_clipped(
                scene,
                text,
                l.add_track,
                l.add_track.x + (l.add_track.width - text.width) / 2.0,
                l.add_track.y + (l.add_track.height - text.height) / 2.0,
                if lit { p.text } else { p.text_muted },
            );
        }
    }

    if let Some(options) = &l.options {
        draw_track_options(scene, theme, labels, chrome, options);
    }

    draw_patch_bay(scene, theme, chrome);

    // The seam the master sits behind, so the eye reads it as a different kind
    // of thing rather than as the strip that happens to be first. Drawn on its
    // *right*, which is the side the strips are on now that the master is
    // pinned to the panel's left edge — on the far side it fell outside the
    // panel entirely and drew nothing.
    if let Some(master) = &l.master
        && !l.list.is_empty()
    {
        fill_rect(
            scene,
            Rect::new(
                master.frame.right() + 2.0,
                master.frame.y,
                m.border_width.max(1.0),
                master.frame.height,
            ),
            p.border,
        );
    }

    // Last, over everything: an open menu is above the panel it hangs from.
    draw_output_menu(scene, theme, labels, chrome);
}

/// One section's picture, decoded once when the theme is worn.
#[derive(Debug, Clone)]
pub struct PanelPicture {
    pub image: vello::peniko::ImageData,
    pub opacity: f32,
    pub fit: crate::theme::BackdropFit,
    pub anchor: [f32; 2],
    pub blend: crate::theme::Blend,
    pub scale: f32,
    pub offset: [f32; 2],
    pub pixelated: bool,
}

/// One layer of a section's stack, ready to draw.
#[derive(Debug, Clone)]
pub enum PanelLayer {
    Picture(PanelPicture),
    /// A shader's picture, found by its key in [`PanelBackdrops::shaders`].
    Shader {
        key: u64,
        opacity: f32,
        blend: crate::theme::Blend,
    },
    Gradient(crate::theme::GradientLayer),
    Solid(Color),
}

pub use crate::backdrop::ShaderFrames;

/// A theme's backdrops as the window draws them: each section's stack,
/// indexed by [`crate::theme::BackdropPanel`] in its `ALL` order, decoded
/// once when the theme is worn — and this frame's shader pictures, which
/// the window's [`crate::backdrop::BackdropRenderer`] makes.
#[derive(Debug, Clone, Default)]
pub struct PanelBackdrops {
    pub layers: [Vec<PanelLayer>; 7],
    pub shaders: ShaderFrames,
    /// Effects at Off: colours only, no picture and no shader.
    pub colours_only: bool,
}

/// Decodes `theme`'s backdrops for drawing.
pub fn decode_backdrops(theme: &Theme) -> PanelBackdrops {
    use crate::theme::Layer;
    PanelBackdrops {
        layers: crate::theme::BackdropPanel::ALL.map(|panel| {
            theme
                .backdrops
                .layers(panel)
                .iter()
                .filter_map(|layer| {
                    Some(match layer {
                        Layer::Image(b) => PanelLayer::Picture(PanelPicture {
                            image: b.decode()?,
                            opacity: b.opacity,
                            fit: b.fit,
                            anchor: b.anchor,
                            blend: b.blend,
                            scale: b.scale,
                            offset: b.offset,
                            pixelated: b.pixelated,
                        }),
                        Layer::Shader(s) => PanelLayer::Shader {
                            key: crate::backdrop::layer_key(s, &theme.palette),
                            opacity: s.opacity,
                            blend: s.blend,
                        },
                        Layer::Gradient(g) => PanelLayer::Gradient(g.clone()),
                        Layer::Solid { color } => PanelLayer::Solid(*color),
                    })
                })
                .collect()
        }),
        shaders: ShaderFrames::default(),
        colours_only: false,
    }
}

/// One section's stack, with what it needs to draw: the frame's shader
/// pictures and the window they span.
#[derive(Debug, Clone, Copy)]
pub struct Section<'a> {
    layers: &'a [PanelLayer],
    shaders: &'a ShaderFrames,
    window: Rect,
    colours_only: bool,
}

/// `panel`'s stack; `None` when it has nothing in it.
fn backdrop_for(
    backdrops: &PanelBackdrops,
    panel: crate::theme::BackdropPanel,
    window: Rect,
) -> Option<Section<'_>> {
    let index = crate::theme::BackdropPanel::ALL
        .iter()
        .position(|p| *p == panel)?;
    let layers = &backdrops.layers[index];
    (!layers.is_empty()).then_some(Section {
        layers,
        shaders: &backdrops.shaders,
        window,
        colours_only: backdrops.colours_only,
    })
}

/// Draws `panel`'s stack over `area`, clipped to it with its corners
/// rounded by `radius`; `window` is what a shader's picture spans. What
/// every section draws through, public so a test can draw one alone.
pub fn draw_section(
    scene: &mut Scene,
    area: Rect,
    radius: f32,
    window: Rect,
    backdrops: &PanelBackdrops,
    panel: crate::theme::BackdropPanel,
) {
    draw_backdrop_rounded(scene, area, radius, backdrop_for(backdrops, panel, window));
}

/// A theme's backdrop behind a panel, clipped to it. Drawn over the panel's
/// ground and its row shading and under everything on it — Ty: *"maybe
/// allowing users to even put background images behind their arrangement or
/// different panels"*.
fn draw_backdrop(scene: &mut Scene, area: Rect, backdrop: Option<Section<'_>>) {
    draw_backdrop_rounded(scene, area, 0.0, backdrop);
}

/// The same, clipped to `area` with its corners rounded by `radius` — a
/// panel's own shape, so a picture does not poke out of its corners.
fn draw_backdrop_rounded(
    scene: &mut Scene,
    area: Rect,
    radius: f32,
    backdrop: Option<Section<'_>>,
) {
    let Some(section) = backdrop else {
        return;
    };
    if area.is_empty() || section.colours_only {
        return;
    }
    let clip = rounded(area, radius);
    let blend_mode = |blend: crate::theme::Blend| match blend {
        crate::theme::Blend::Normal => BlendMode::default(),
        crate::theme::Blend::Add => {
            BlendMode::new(vello::peniko::Mix::Normal, vello::peniko::Compose::Plus)
        }
    };
    for layer in section.layers {
        match layer {
            PanelLayer::Picture(picture) => {
                let image = &picture.image;
                if picture.opacity <= 0.0 {
                    continue;
                }
                let tiles = crate::theme::backdrop_tiles_scaled(
                    area,
                    image.width as f32,
                    image.height as f32,
                    picture.fit,
                    picture.anchor,
                    picture.scale,
                    picture.offset,
                );
                if tiles.is_empty() {
                    continue;
                }
                scene.push_layer(
                    Fill::NonZero,
                    blend_mode(picture.blend),
                    picture.opacity,
                    Affine::IDENTITY,
                    &clip,
                );
                let brush = vello::peniko::ImageBrush {
                    image: image.clone(),
                    sampler: vello::peniko::ImageSampler::new().with_quality(
                        if picture.pixelated {
                            vello::peniko::ImageQuality::Low
                        } else {
                            vello::peniko::ImageQuality::Medium
                        },
                    ),
                };
                for tile in tiles {
                    scene.draw_image(
                        &brush,
                        Affine::translate((tile.x as f64, tile.y as f64))
                            * Affine::scale_non_uniform(
                                tile.width as f64 / image.width as f64,
                                tile.height as f64 / image.height as f64,
                            ),
                    );
                }
                scene.pop_layer();
            }
            PanelLayer::Shader {
                key,
                opacity,
                blend,
            } => {
                // Not drawn yet, or did not compile: the section shows its
                // own colour.
                let Some(image) = section.shaders.get(*key) else {
                    continue;
                };
                let w = section.window;
                if *opacity <= 0.0 || w.is_empty() {
                    continue;
                }
                scene.push_layer(
                    Fill::NonZero,
                    blend_mode(*blend),
                    *opacity,
                    Affine::IDENTITY,
                    &clip,
                );
                let brush = vello::peniko::ImageBrush {
                    image: image.clone(),
                    sampler: vello::peniko::ImageSampler::new()
                        .with_quality(vello::peniko::ImageQuality::Medium),
                };
                // The picture spans the whole window, so every section
                // showing it shows its own part of one scene.
                scene.draw_image(
                    &brush,
                    Affine::translate((w.x as f64, w.y as f64))
                        * Affine::scale_non_uniform(
                            w.width as f64 / image.width as f64,
                            w.height as f64 / image.height as f64,
                        ),
                );
                scene.pop_layer();
            }
            PanelLayer::Gradient(g) => {
                if g.opacity <= 0.0 || g.stops.is_empty() {
                    continue;
                }
                let stops: Vec<vello::peniko::ColorStop> = g
                    .stops
                    .iter()
                    .map(|(at, c)| vello::peniko::ColorStop::from((*at, c.to_peniko())))
                    .collect();
                let (cx, cy) = (
                    (area.x + area.width / 2.0) as f64,
                    (area.y + area.height / 2.0) as f64,
                );
                let gradient = if g.radial {
                    let r = (area.width.hypot(area.height) / 2.0) as f64;
                    vello::peniko::Gradient::new_radial((cx, cy), r as f32)
                } else {
                    // Through the middle, far enough each way to reach the
                    // corners at any angle.
                    let (s, c) = (g.angle as f64).to_radians().sin_cos();
                    let reach =
                        ((area.width as f64 * c).abs() + (area.height as f64 * s).abs()) / 2.0;
                    vello::peniko::Gradient::new_linear(
                        (cx - c * reach, cy - s * reach),
                        (cx + c * reach, cy + s * reach),
                    )
                }
                .with_stops(stops.as_slice());
                scene.push_layer(
                    Fill::NonZero,
                    blend_mode(g.blend),
                    g.opacity,
                    Affine::IDENTITY,
                    &clip,
                );
                scene.fill(Fill::NonZero, Affine::IDENTITY, &gradient, None, &clip);
                scene.pop_layer();
            }
            PanelLayer::Solid(color) => {
                scene.fill(
                    Fill::NonZero,
                    Affine::IDENTITY,
                    color.to_peniko(),
                    None,
                    &clip,
                );
            }
        }
    }
}

/// Every section on screen this frame and where it is: what the window's
/// backdrop renderer draws shader pictures for. Follows `draw_window`'s own
/// choices — the start menu shows only the window's ground; the editor
/// panel shows the roll or the mixer, whichever tab is on.
pub fn backdrop_uses(
    layout: &WindowLayout,
    has_studio: bool,
    welcome: bool,
    tab: EditorTab,
) -> Vec<(crate::theme::BackdropPanel, Rect)> {
    use crate::theme::BackdropPanel as P;
    let mut uses = vec![(P::Window, layout.window)];
    if welcome {
        return uses;
    }
    uses.push((P::Transport, layout.transport));
    if has_studio {
        uses.push((P::Channels, layout.rack.frame));
        uses.push((P::Browser, layout.browser.frame));
        if !layout.timeline.frame.is_empty() {
            uses.push((P::Arrangement, layout.timeline.frame));
        }
    }
    let editor = match tab {
        EditorTab::Roll => P::Roll,
        EditorTab::Mixer => P::Mixer,
    };
    uses.push((editor, layout.panel.frame));
    uses.retain(|(_, r)| !r.is_empty());
    uses
}

/// The patch bay under the strips: a jack pair per strip, and every cable.
///
/// The cables are drawn dim and then lit — the selected track's, and the ones
/// arriving at it, on top — so the whole routing reads at a glance and the
/// track being worked on reads first. Clipped to the bay: a cable whipping up
/// when its strip jumps is a cable, not something drawn over a fader.
fn draw_patch_bay(scene: &mut Scene, theme: &Theme, chrome: &MixerChrome<'_>) {
    let p = &theme.palette;
    let bay = chrome.layout.patch;
    if bay.is_empty() {
        return;
    }
    // The ground's colour, as see-through as the panels, so a theme's
    // mixer picture reaches the bottom of the panel rather than stopping
    // at the bay.
    fill_rect(scene, bay, p.window.with_alpha(p.panel.0[3]));
    fill_rect(
        scene,
        Rect::new(bay.x, bay.y, bay.width, theme.metrics.border_width.max(1.0)),
        if chrome.seam_hot { p.accent } else { p.border },
    );
    // The handle: a short grip mid-way along the top edge, so the edge reads
    // as something to take hold of.
    let grip = Rect::new(bay.x + bay.width / 2.0 - 18.0, bay.y - 1.5, 36.0, 3.0);
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        if chrome.seam_hot {
            p.accent
        } else {
            p.text_muted.with_alpha(0x90)
        }
        .to_peniko(),
        None,
        &vello::kurbo::RoundedRect::new(
            grip.x as f64,
            grip.y as f64,
            grip.right() as f64,
            grip.bottom() as f64,
            1.5,
        ),
    );

    let clip = if chrome.carrying_cable {
        chrome.layout.body
    } else {
        bay
    };
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            clip.x as f64,
            clip.y as f64,
            clip.right() as f64,
            clip.bottom() as f64,
        ),
    );

    let circle = |at: crate::cables::Pt, r: f32| {
        vello::kurbo::Circle::new((at[0] as f64, at[1] as f64), r as f64)
    };
    // The jacks: a dark hole with a rim — the input's rim plain, the
    // output's in the track's colour, which is also the colour of every
    // cable that leaves it.
    let l = &chrome.layout;
    for layout in l.strips.iter().chain(l.master.iter()) {
        let Some(jacks) = l.jacks(layout.index) else {
            continue;
        };
        let strip = chrome.strips.get(layout.index);
        let tint = strip.map_or(p.text_muted, |s| Color(s.color));
        // The master has no output jack: it goes to the speakers, and a
        // socket nothing can ever be plugged into is a question, not a mark.
        let output = strip
            .is_none_or(|s| !s.is_master)
            .then_some((jacks.output, tint));
        for (at, rim) in std::iter::once((jacks.input, p.text_muted)).chain(output) {
            scene.fill(
                Fill::NonZero,
                Affine::IDENTITY,
                Color::rgba(0, 0, 0, 0xc0).to_peniko(),
                None,
                &circle(at, 4.0),
            );
            scene.stroke(
                &Stroke::new(1.5),
                Affine::IDENTITY,
                rim.to_peniko(),
                None,
                &circle(at, 4.5),
            );
        }
    }

    let dim = chrome.cables.iter().filter(|c| !c.lit);
    let lit = chrome.cables.iter().filter(|c| c.lit);
    for cable in dim.chain(lit) {
        let [a, b] = [cable.points.first(), cable.points.last()];
        let (Some(&a), Some(&b)) = (a, b) else {
            continue;
        };
        let opacity = cable.alpha * if cable.lit { 1.0 } else { 0.42 };
        let alpha = |base: u8| (base as f32 * opacity).round() as u8;
        let width: f32 = match (cable.knob.is_some(), cable.lit) {
            (false, true) => 3.2,
            (false, false) => 2.6,
            (true, _) => 2.0,
        };

        // Through the midpoints, so the rope's pieces read as one curve.
        let mut path = BezPath::new();
        path.move_to((a[0] as f64, a[1] as f64));
        let points = &cable.points;
        for i in 1..points.len().saturating_sub(1) {
            let (q, r) = (points[i], points[i + 1]);
            path.quad_to(
                (q[0] as f64, q[1] as f64),
                (((q[0] + r[0]) / 2.0) as f64, ((q[1] + r[1]) / 2.0) as f64),
            );
        }
        path.line_to((b[0] as f64, b[1] as f64));

        // A dark sleeve under the colour, so a cable crossing another reads
        // as in front of it rather than as a blend of the two.
        scene.stroke(
            &Stroke::new((width + 1.6) as f64).with_caps(vello::kurbo::Cap::Round),
            Affine::IDENTITY,
            Color::rgba(0, 0, 0, alpha(0x90)).to_peniko(),
            None,
            &path,
        );
        scene.stroke(
            &Stroke::new(width as f64).with_caps(vello::kurbo::Cap::Round),
            Affine::IDENTITY,
            Color(cable.color).with_alpha(alpha(0xff)).to_peniko(),
            None,
            &path,
        );

        // Which way it flows: one small chevron near the jack it feeds,
        // in the wire's own colour over the same dark sleeve — one mark per
        // wire rather than a dashed line, so a busy bay stays readable.
        if let Some((at, dir)) = cable.arrow() {
            let size = 4.5_f32;
            let back = [-dir[0] * size, -dir[1] * size];
            let side = [-dir[1] * size * 0.8, dir[0] * size * 0.8];
            let tip = [at[0] + dir[0] * size * 0.5, at[1] + dir[1] * size * 0.5];
            let mut chevron = BezPath::new();
            chevron.move_to((
                (tip[0] + back[0] + side[0]) as f64,
                (tip[1] + back[1] + side[1]) as f64,
            ));
            chevron.line_to((tip[0] as f64, tip[1] as f64));
            chevron.line_to((
                (tip[0] + back[0] - side[0]) as f64,
                (tip[1] + back[1] - side[1]) as f64,
            ));
            let round = |w: f32| {
                Stroke::new(w as f64)
                    .with_caps(vello::kurbo::Cap::Round)
                    .with_join(vello::kurbo::Join::Round)
            };
            scene.stroke(
                &round(width + 2.4),
                Affine::IDENTITY,
                Color::rgba(0, 0, 0, alpha(0x90)).to_peniko(),
                None,
                &chevron,
            );
            scene.stroke(
                &round(width.max(2.0)),
                Affine::IDENTITY,
                Color(cable.color).with_alpha(alpha(0xff)).to_peniko(),
                None,
                &chevron,
            );
        }

        // The plugs. A loose end is a bare plug, bigger, with nothing to go
        // into — the "this goes nowhere" the strip had no mark for.
        let plug = p.text.with_alpha(alpha(0xe0));
        scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            plug.to_peniko(),
            None,
            &circle(a, 2.6),
        );
        scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            plug.to_peniko(),
            None,
            &circle(b, if cable.plugged { 2.6 } else { 3.4 }),
        );
    }

    // The send knobs, over every cable: a knob under another track's wire
    // would be one you could not reach.
    for cable in chrome.cables.iter().filter(|c| c.alpha >= 1.0) {
        let (Some(knob), Some(db)) = (cable.knob, cable.level_db) else {
            continue;
        };
        let r = crate::cables::KNOB_RADIUS + 1.0;
        let value = (db - crate::canvas::MIN_SEND_DB)
            / (crate::canvas::MAX_SEND_DB - crate::canvas::MIN_SEND_DB);
        draw_knob(
            scene,
            theme,
            Rect::new(knob[0] - r, knob[1] - r, r * 2.0, r * 2.0),
            value,
            chrome.cable_hot == Some(cable.key),
            false,
        );
    }

    scene.pop_layer();
}

/// The track-options column (TDD §13.2, §13.4).
fn draw_track_options(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &MixerChrome<'_>,
    options: &crate::canvas::TrackOptionsLayout,
) {
    use crate::canvas::{MixerHit, OptionsHit};

    // Drawn over other content: solid, whatever the theme's panels are.
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    let hovering = |what: OptionsHit| chrome.hover == Some(MixerHit::Options(what));
    let Some(strip) = chrome.strips.get(options.track) else {
        return;
    };

    fill_rect_rounded(scene, options.frame, m.corner_radius, p.panel);
    stroke_rect_rounded(
        scene,
        options.frame.inset(0.5),
        m.corner_radius,
        m.border_width.max(1.0),
        p.border,
    );

    // The track's own colour, the same cap its strip wears — which is what
    // says the column and the highlighted strip are one thing.
    fill_rect(
        scene,
        Rect::new(options.frame.x, options.frame.y, options.frame.width, 3.0),
        if strip.is_master {
            p.accent
        } else {
            Color(strip.color)
        },
    );

    let row_text = |scene: &mut Scene, caption: &str, rect: Rect, x: f32, colour: Color| {
        if let Some(text) = labels_get(labels, caption) {
            draw_text_clipped(
                scene,
                text,
                rect,
                x,
                rect.y + (rect.height - text.height) / 2.0,
                colour,
            );
        }
    };

    row_text(
        scene,
        &strip.name,
        options.title,
        options.title.x + 2.0,
        p.text,
    );
    if chrome.renaming == Some(options.track) {
        // The width is read separately from the draw, so a name backspaced
        // down to nothing still shows a caret: an empty field with nothing in
        // it at all is one you cannot tell from a dead panel, and clearing the
        // name is the first thing anybody does when renaming.
        let width = labels_get(labels, &strip.name).map_or(0.0, |text| text.width);
        draw_rename_marks(
            scene,
            theme,
            options.title,
            options.title.x + 3.0,
            width,
            chrome.rename,
        );
    }

    // Where it comes from (TDD §15.4). Above the output row, so the column
    // reads top to bottom as a signal path.
    if !options.input.is_empty() {
        let lit = hovering(OptionsHit::Input);
        fill_rect_rounded(
            scene,
            options.input,
            m.corner_radius * 0.5,
            if lit { p.border } else { p.panel_header },
        );
        let caption = chrome.input_label.clone();
        row_text(
            scene,
            &caption,
            options.input,
            options.input.x + 4.0,
            if lit { p.text } else { p.text_muted },
        );
    }

    if !options.monitor.is_empty() {
        let lit = hovering(OptionsHit::Monitor);
        let fill = if chrome.monitoring {
            p.accent
        } else if lit {
            p.border
        } else {
            p.panel_header
        };
        fill_rect_rounded(scene, options.monitor, m.corner_radius * 0.5, fill);
        if let Some(shaped) = labels.get(MONITOR) {
            draw_text_clipped(
                scene,
                shaped,
                options.monitor,
                options.monitor.x + (options.monitor.width - shaped.width) / 2.0,
                options.monitor.y + (options.monitor.height - shaped.height) / 2.0,
                if chrome.monitoring {
                    p.panel
                } else {
                    p.text_muted
                },
            );
        }
    }

    // Where it goes (§13.2).
    if !options.output.is_empty() {
        let lit = hovering(OptionsHit::Output);
        fill_rect_rounded(
            scene,
            options.output,
            m.corner_radius * 0.5,
            if lit { p.border } else { p.panel_header },
        );
        let caption = chrome.output_label.clone();
        row_text(
            scene,
            &caption,
            options.output,
            options.output.x + 4.0,
            if lit { p.text } else { p.text_muted },
        );
    }

    row_text(
        scene,
        EFFECTS_HEADING,
        options.inserts_title,
        options.inserts_title.x + 2.0,
        p.text_muted,
    );

    for row in &options.inserts {
        let Some(insert) = strip.inserts.get(row.slot) else {
            continue;
        };
        // Where the dragged row would land, drawn as the row's own highlight
        // so a reorder shows what it is about to do rather than only what it
        // has done.
        let landing = chrome.insert_drag.is_some_and(|(_, over)| over == row.slot);
        let lit = landing
            || hovering(OptionsHit::Insert(row.slot))
            || hovering(OptionsHit::Grip(row.slot))
            || hovering(OptionsHit::Bypass(row.slot))
            || hovering(OptionsHit::Remove(row.slot));
        fill_rect_rounded(
            scene,
            row.frame.inset(1.0),
            m.corner_radius * 0.5,
            if landing {
                p.accent
            } else if lit {
                p.border
            } else {
                p.panel_header
            },
        );

        // A filled dot is in the chain, a hollow one is out — the same shape
        // the strip's own rack uses, because they are the same switch.
        let dot_size = (row.bypass.height * 0.4).min(7.0);
        fill_rect_rounded(
            scene,
            Rect::new(
                row.bypass.x + (row.bypass.width - dot_size) / 2.0,
                row.bypass.y + (row.bypass.height - dot_size) / 2.0,
                dot_size,
                dot_size,
            ),
            dot_size / 2.0,
            if insert.bypassed {
                p.text_muted
            } else {
                p.accent
            },
        );
        row_text(
            scene,
            &insert.label,
            row.name,
            row.name.x + 2.0,
            if insert.missing {
                // The alarm colour: a plugin that is not on this machine is
                // silent, and a name in the ordinary colour would say it
                // is playing.
                p.meter_peak
            } else if insert.bypassed {
                p.text_muted
            } else {
                p.text
            },
        );
        // Wet/dry, as a **dial** with its number beside it. A knob rather than
        // a groove because that is what it is: a mix is a setting you turn to
        // taste, and a horizontal bar in a rack of them reads as a level.
        if !row.mix.is_empty() {
            let dial = crate::canvas::insert_mix_dial(row.mix);
            let hot = hovering(OptionsHit::InsertMix(row.slot));
            draw_knob(
                scene,
                theme,
                dial,
                insert.mix.clamp(0.0, 1.0),
                hot,
                insert.mix_automated,
            );
            let caption = crate::canvas::format_mix(insert.mix);
            let beside = Rect::new(
                dial.right() + 2.0,
                row.mix.y,
                (row.mix.right() - dial.right() - 2.0).max(0.0),
                row.mix.height,
            );
            if let Some(text) = labels_get(labels, &caption)
                && !beside.is_empty()
            {
                draw_text_clipped(
                    scene,
                    text,
                    beside,
                    beside.x,
                    beside.y + (beside.height - text.height) / 2.0,
                    if insert.bypassed {
                        p.text_muted
                    } else {
                        p.text
                    },
                );
            }
        }
        row_text(scene, GRIP, row.grip, row.grip.x + 2.0, p.text_muted);
        row_text(
            scene,
            REMOVE,
            row.remove,
            row.remove.x + (row.remove.width - 6.0).max(0.0) / 2.0,
            if hovering(OptionsHit::Remove(row.slot)) {
                p.text
            } else {
                p.text_muted
            },
        );
    }

    if !options.add_insert.is_empty() {
        let lit = hovering(OptionsHit::AddInsert);
        if lit {
            fill_rect_rounded(
                scene,
                options.add_insert.inset(1.0),
                m.corner_radius * 0.5,
                p.border,
            );
        }
        row_text(
            scene,
            ADD_EFFECT,
            options.add_insert,
            options.add_insert.x + 4.0,
            if lit { p.text } else { p.text_muted },
        );
    }

    // --- the sends (§13.2) ---
    if !options.sends_title.is_empty() {
        row_text(
            scene,
            SENDS_HEADING,
            options.sends_title,
            options.sends_title.x + 2.0,
            p.text_muted,
        );
    }
    for row in &options.sends {
        let Some(send) = strip.sends.get(row.index) else {
            continue;
        };
        let lit = hovering(OptionsHit::Send(row.index))
            || hovering(OptionsHit::SendTap(row.index))
            || hovering(OptionsHit::SendLevel(row.index))
            || hovering(OptionsHit::SendRemove(row.index));
        fill_rect_rounded(
            scene,
            row.frame.inset(1.0),
            m.corner_radius * 0.5,
            if lit { p.border } else { p.panel_header },
        );

        // The tap point, as the two letters that name it. A switch with two
        // answers, so it says which one is on rather than dropping a menu.
        row_text(
            scene,
            if send.pre_fader { SEND_PRE } else { SEND_POST },
            row.tap,
            row.tap.x + 1.0,
            if send.pre_fader {
                p.accent
            } else {
                p.text_muted
            },
        );
        row_text(
            scene,
            &send.target_name,
            row.target,
            row.target.x + 2.0,
            p.text,
        );

        // The level: a groove filled from the left, the way a horizontal
        // fader reads, with its value written over it. A number alone would be
        // exact and unreadable at a glance; a bar alone would be readable and
        // unrepeatable.
        if !row.level.is_empty() {
            let groove = row.level.inset(2.0);
            fill_rect_rounded(scene, groove, 2.0, p.panel);
            let at = crate::canvas::send_x_of_level(groove, send.level_db);
            fill_rect_rounded(
                scene,
                Rect::new(groove.x, groove.y, (at - groove.x).max(0.0), groove.height),
                2.0,
                p.accent,
            );
            let caption = crate::canvas::format_send_db(send.level_db);
            if let Some(text) = labels_get(labels, &caption) {
                draw_text_clipped(
                    scene,
                    text,
                    groove,
                    groove.right() - text.width - 2.0,
                    groove.y + (groove.height - text.height) / 2.0,
                    p.text,
                );
            }
        }
        row_text(
            scene,
            REMOVE,
            row.remove,
            row.remove.x + (row.remove.width - 6.0).max(0.0) / 2.0,
            if hovering(OptionsHit::SendRemove(row.index)) {
                p.text
            } else {
                p.text_muted
            },
        );
    }
    if !options.add_send.is_empty() {
        let lit = hovering(OptionsHit::AddSend);
        if lit {
            fill_rect_rounded(
                scene,
                options.add_send.inset(1.0),
                m.corner_radius * 0.5,
                p.border,
            );
        }
        row_text(
            scene,
            ADD_SEND,
            options.add_send,
            options.add_send.x + 4.0,
            if lit { p.text } else { p.text_muted },
        );
    }
}

/// The output row's menu. The same object the rack's route chip drops, over
/// the same list of names.
fn draw_output_menu(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &MixerChrome<'_>) {
    // Only one is ever open — a press anywhere shuts whichever was.
    let Some(menu) = chrome.output_menu.or(chrome.send_menu) else {
        return;
    };
    if menu.frame.is_empty() {
        return;
    }
    // Drawn over other content: solid grounds (`Palette::solid`).
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    fill_rect_rounded(scene, menu.frame, m.corner_radius, p.border);
    fill_rect_rounded(
        scene,
        menu.frame.inset(1.0),
        m.corner_radius,
        p.panel_header,
    );

    // Where the *output* already goes, so the menu says where you are as well
    // as where you could go. A send menu is picking a new destination and has
    // no current row to mark.
    let current = chrome.output_menu.map(|_| match chrome.output {
        Some(track) => crate::canvas::RouteChoice::Track(track),
        None => crate::canvas::RouteChoice::Master,
    });
    for (choice, rect) in &menu.items {
        if rect.is_empty() {
            continue;
        }
        let on = current == Some(*choice);
        if on {
            fill_rect_rounded(scene, *rect, m.corner_radius, p.accent);
        }
        let caption = menu.label(*choice, chrome.route_names);
        let Some(text) = labels.get(&caption) else {
            continue;
        };
        let colours: Vec<[u8; 4]> = chrome.strips.iter().map(|s| s.color).collect();
        let text_x = draw_route_swatch(scene, theme, *rect, *choice, &colours);
        draw_text_clipped(
            scene,
            text,
            *rect,
            text_x,
            rect.y + (rect.height - text.height) / 2.0,
            if on {
                p.panel
            } else if *choice == crate::canvas::RouteChoice::New {
                p.text_muted
            } else {
                p.text
            },
        );
    }
}

fn draw_mixer_strip(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &MixerChrome<'_>,
    layout: &crate::canvas::MixerStripLayout,
    strip: &crate::document::MixerStrip,
    peaks: [f32; 2],
) {
    use crate::canvas::{MixerHit, fader_y_of_db, format_gain_db, format_pan, pan_x_of};

    let p = &theme.palette;
    let m = &theme.metrics;
    let hovering = |what: MixerHit| chrome.hover == Some(what);

    fill_rect_rounded(scene, layout.frame, m.corner_radius, p.panel);

    // The selected strip, ringed. Without it the track-options column beside
    // the master is a panel of controls with nothing saying what they are
    // about — and the report that started this was *"i am not able to click on
    // any of these to select them"*, which is as much about there being no
    // visible answer as about the press.
    if chrome.selected == layout.index {
        stroke_rect_rounded(
            scene,
            layout.frame.inset(0.5),
            m.corner_radius,
            m.border_width.max(1.0) * 2.0,
            p.accent,
        );
    }

    // Named from elsewhere — a rack row's route chip, an audio block — ringed
    // in its own colour, so where a sound goes is seen from both ends
    // (`docs/ux-routing-and-learning-plan.md` §3). Over the selection's ring:
    // it is the more recent thing the pointer said.
    if chrome.strip_glow == Some(layout.index) {
        stroke_rect_rounded(
            scene,
            layout.frame.inset(0.5),
            m.corner_radius,
            m.border_width.max(1.0) * 2.0,
            if strip.is_master {
                p.accent
            } else {
                Color(strip.color)
            },
        );
    }

    // The track's own colour as a cap along the top, which is what makes a
    // strip findable at a glance on a project with twenty of them.
    let cap = Rect::new(layout.frame.x, layout.frame.y, layout.frame.width, 3.0);
    fill_rect(
        scene,
        cap,
        if strip.is_master {
            p.accent
        } else {
            Color(strip.color)
        },
    );

    // **The chain read-out**: one dot per insert, in chain order, dimmed where
    // one is switched out. No names — the track-options column draws those in
    // full for whichever track is selected, and drawing them twice is what
    // took the height off the fader.
    //
    // What a dot says that the column cannot: this is every strip at once, so
    // "which of these has anything on it, and is anything switched out" is
    // answerable without clicking through sixteen tracks.
    if !layout.chain.is_empty() && !strip.inserts.is_empty() {
        use crate::canvas::{CHAIN_DOT, CHAIN_DOT_GAP};
        let row = layout.chain;
        let pitch = CHAIN_DOT + CHAIN_DOT_GAP;
        // As many as fit, and then one half-height mark to say there are more
        // — a count that ran off the end of the strip would say nothing at all.
        let room = ((row.width + CHAIN_DOT_GAP) / pitch).floor().max(0.0) as usize;
        let shown = strip.inserts.len().min(room);
        let overflowing = strip.inserts.len() > shown;
        let size = CHAIN_DOT.min(row.height);
        let y = row.y + (row.height - size) / 2.0;
        for (slot, insert) in strip.inserts.iter().take(shown).enumerate() {
            let dot = Rect::new(row.x + slot as f32 * pitch, y, size, size);
            // The last one becomes the "and more" mark rather than being drawn
            // as an effect it might not be.
            let more = overflowing && slot + 1 == shown;
            fill_rect_rounded(
                scene,
                if more {
                    Rect::new(dot.x, dot.y + size / 3.0, size, (size / 3.0).max(1.0))
                } else {
                    dot
                },
                size / 2.0,
                if more || insert.bypassed {
                    p.text_muted
                } else {
                    Color(strip.color)
                },
            );
        }
    }

    // The grip a strip is carried by: three dots at the name's left end,
    // brighter under the pointer — the cue that the row can be reordered.
    if !layout.grip.is_empty() {
        let lit = hovering(MixerHit::Grip(layout.index));
        let cx = layout.grip.x + layout.grip.width / 2.0;
        let cy = layout.grip.y + layout.grip.height / 2.0;
        for dy in [-3.5, 0.0, 3.5] {
            fill_rect_rounded(
                scene,
                Rect::new(cx - 1.0, cy + dy - 1.0, 2.0, 2.0),
                1.0,
                if lit { p.text } else { p.text_muted },
            );
        }
    }
    // The name starts past the grip.
    let name_x = if layout.grip.is_empty() {
        layout.name.x
    } else {
        layout.grip.right()
    };
    let renaming = chrome.renaming == Some(layout.index);
    if let Some(text) = labels_get(labels, &strip.name) {
        draw_text_clipped(
            scene,
            text,
            layout.name,
            name_x + 2.0,
            layout.name.y + (layout.name.height - text.height) / 2.0,
            if renaming || hovering(MixerHit::Name(layout.index)) {
                p.text
            } else {
                p.text_muted
            },
        );
    }
    // What feeds it, under the name, small and muted: an answer to "what
    // arrives here" that needs no click (`canvas::fed_by_caption`).
    if !layout.fed.is_empty()
        && let Some(fed) = chrome.fed_by.get(layout.index).filter(|f| !f.is_empty())
        && let Some(text) = labels.get_small(fed)
    {
        draw_text_clipped(
            scene,
            text,
            layout.fed,
            layout.fed.x + 2.0,
            layout.fed.y + (layout.fed.height - text.height) / 2.0,
            p.text_muted,
        );
    }
    // The same caret the rack's rows and the arrangement's lanes get, so "this
    // is a field you are typing in" looks the same everywhere — and outside
    // the name's own `if let`, so a name backspaced to nothing still has one.
    if renaming {
        let width = labels_get(labels, &strip.name).map_or(0.0, |text| text.width);
        draw_rename_marks(
            scene,
            theme,
            layout.name,
            name_x + 3.0,
            width,
            chrome.rename,
        );
    }

    // --- the pan: a groove, and the distance it has been moved off centre.
    if !layout.pan.is_empty() {
        let groove = Rect::new(
            layout.pan.x,
            layout.pan.y + layout.pan.height / 2.0 - 1.5,
            layout.pan.width,
            3.0,
        );
        // The groove takes the border ink rather than the window's: on this
        // theme the window colour and the panel's are four steps apart, so a
        // control at rest was a track nobody could see there was anything to
        // grab. Found by looking at the frame, not by thinking about it.
        fill_rect(scene, groove, p.border);
        let centre = layout.pan.x + layout.pan.width / 2.0;
        let at = pan_x_of(layout.pan, strip.pan);
        fill_rect(
            scene,
            Rect::new(centre.min(at), groove.y, (at - centre).abs(), groove.height),
            p.accent,
        );
        fill_rect(
            scene,
            Rect::new(at - 2.0, layout.pan.y, 4.0, layout.pan.height),
            if hovering(MixerHit::Pan(layout.index)) {
                p.text
            } else {
                p.text_muted
            },
        );
    }

    // --- the fader: the travel, how much of it is in use, and the handle.
    if !layout.fader.is_empty() {
        let groove = Rect::new(
            layout.fader.x + layout.fader.width / 2.0 - 2.0,
            layout.fader.y,
            4.0,
            layout.fader.height,
        );
        fill_rect(scene, groove, p.border);
        // Unity, marked on the groove — the fader's own zero, and the thing
        // the detent snaps back to.
        let unity = fader_y_of_db(layout.fader, 0.0);
        fill_rect(
            scene,
            Rect::new(layout.fader.x, unity - 0.5, layout.fader.width, 1.0),
            p.grid_line,
        );
        let top = layout.handle.y + layout.handle.height / 2.0;
        fill_rect(
            scene,
            Rect::new(
                groove.x,
                top,
                groove.width,
                (groove.bottom() - top).max(0.0),
            ),
            if strip.mute { p.text_muted } else { p.accent },
        );
        fill_rect_rounded(
            scene,
            layout.handle,
            2.0,
            if hovering(MixerHit::Fader(layout.index)) {
                p.text
            } else {
                p.text_muted
            },
        );
    }

    // --- the meter, one bar per channel.
    if !layout.meter.is_empty() {
        fill_rect(scene, layout.meter, p.border);
        let bar = ((layout.meter.width - 1.0) / 2.0).max(0.0);
        for (channel, peak) in peaks.iter().enumerate() {
            let x = layout.meter.x + channel as f32 * (bar + 1.0);
            // Green, amber, red up the bar, each where the level crossed
            // into it — the transport bar's zones, so the two agree.
            for (from, to, zone) in crate::transport::meter_segments(linear_db(*peak)) {
                let bottom = layout.meter.bottom() - layout.meter.height * from;
                let top = layout.meter.bottom() - layout.meter.height * to;
                fill_rect(
                    scene,
                    Rect::new(x, top, bar, bottom - top),
                    p.meter_zone(zone),
                );
            }
        }
    }

    // --- the meter's scale and the fader's marks (a user's report,
    // 2026-12-07: *"read both the signal level and the fader setting at a
    // glance"*). A tick at each level, its number where it fits.
    if !layout.meter_scale.is_empty() {
        let scale = layout.meter_scale;
        for db in crate::transport::METER_SCALE_MARKS {
            let y = (layout.meter.bottom() - layout.meter.height * meter_fill(*db)).round();
            fill_rect(
                scene,
                Rect::new(scale.x, y, 3.0, 1.0),
                p.meter_zone(crate::transport::meter_zone(*db))
                    .with_alpha(0xc0),
            );
            if let Some(text) = labels.get_styled(
                &crate::transport::format_scale_db(*db),
                crate::canvas::mixer_scale_style(),
            ) && text.width <= scale.width - 4.0
            {
                let top = (y - text.height / 2.0).clamp(
                    scale.y - text.height / 2.0,
                    scale.bottom() - text.height / 2.0,
                );
                draw_text(scene, text, scale.x + 4.0, top, p.text_muted);
            }
        }
    }
    if !layout.fader_scale.is_empty() {
        let scale = layout.fader_scale;
        for db in crate::canvas::FADER_SCALE_MARKS {
            let y = fader_y_of_db(layout.fader, *db).round();
            fill_rect(
                scene,
                Rect::new(scale.right() - 3.0, y, 3.0, 1.0),
                if *db == 0.0 { p.text } else { p.text_muted },
            );
            if let Some(text) = labels.get_styled(
                &crate::transport::format_scale_db(*db),
                crate::canvas::mixer_scale_style(),
            ) && text.width <= scale.width - 4.0
            {
                let top = (y - text.height / 2.0).clamp(
                    scale.y - text.height / 2.0,
                    scale.bottom() - text.height / 2.0,
                );
                draw_text(
                    scene,
                    text,
                    scale.right() - 4.0 - text.width,
                    top,
                    p.text_muted,
                );
            }
        }
    }

    // --- the two switches, as icons — Ty: *"turn the mute and solo buttons
    // on the tracks into actual icons and not letters inside of buttons"*.
    // The lanes' and the rack's are drawn the same way.
    for (rect, icon, on, colour, what) in [
        (
            layout.mute,
            crate::icon::Icon::Mute,
            strip.mute,
            p.meter_peak,
            MixerHit::Mute(layout.index),
        ),
        (
            layout.solo,
            crate::icon::Icon::Solo,
            strip.solo,
            p.accent,
            MixerHit::Solo(layout.index),
        ),
    ] {
        draw_switch_icon(scene, p, rect, icon, on, colour, hovering(what));
    }

    // --- the read-out. The gain, except while the pan is the thing moving:
    // a control being dragged has to say what it is doing, and the pan groove
    // is too short to write a number in.
    let reading = if chrome.active == Some(MixerHit::Pan(layout.index)) {
        format_pan(strip.pan)
    } else {
        format_gain_db(strip.gain_db)
    };
    if let Some(text) = labels_get(labels, &reading)
        && !layout.value.is_empty()
    {
        draw_text_clipped(
            scene,
            text,
            layout.value,
            layout.value.x + ((layout.value.width - text.width) / 2.0).max(1.0),
            layout.value.y + (layout.value.height - text.height) / 2.0,
            p.text,
        );
    }
}

/// A linear peak as decibels, floored where the meters' scale is.
fn linear_db(linear: f32) -> f32 {
    if linear <= 0.0 {
        return crate::transport::METER_FLOOR_DB;
    }
    (20.0 * linear.log10()).max(crate::transport::METER_FLOOR_DB)
}

/// The song end to end, with the loop range shaded and the playhead on top.
fn draw_ruler(scene: &mut Scene, theme: &Theme, ruler: Rect, view: &TransportView, marker: i64) {
    if ruler.is_empty() {
        return;
    }
    let p = &theme.palette;
    // A groove rather than the bar's own colour, so the playhead has something
    // to travel along even at position zero.
    let track = ruler.inset(ruler.height * 0.3);
    fill_rect(scene, track, ruler_track_ink(p));

    if view.looping && view.length_samples > 0 {
        let (from, to) = view.loop_range_samples;
        let x0 = playhead_x(track, from, view.length_samples);
        let x1 = playhead_x(track, to, view.length_samples);
        fill_rect(
            scene,
            Rect::new(x0, track.y, (x1 - x0).max(0.0), track.height),
            p.selection,
        );
    }

    if !view.available {
        return;
    }

    // The time marker, under the playhead: where play will start from, and
    // where a stop comes back to. Drawn as a flag rather than a line so it is
    // not mistaken for the playhead when the two are in the same place —
    // which, the moment after a stop, they always are.
    if view.length_samples > 0 {
        let mx = playhead_x(track, marker, view.length_samples);
        fill_rect(scene, Rect::new(mx, ruler.y, 1.0, ruler.height), p.accent);
        fill_rect(
            scene,
            Rect::new(mx, ruler.y, MARKER_FLAG_WIDTH, MARKER_FLAG_HEIGHT).intersection(&ruler),
            p.accent,
        );
    }

    // Two logical pixels wide and drawn over everything: the playhead is the
    // one thing in the bar you look for rather than at.
    let x = playhead_x(track, view.position_sample, view.length_samples);
    fill_rect(
        scene,
        Rect::new(x - 1.0, ruler.y, 2.0, ruler.height),
        p.playhead,
    );
}

/// The time bar's groove: see-through, so the bar — and a theme's picture
/// behind it — shows through. Ty: *"the time bar at the top should be semi
/// transparent in general instead of being a solid color."*
pub fn ruler_track_ink(p: &crate::theme::Palette) -> Color {
    p.grid_line.with_alpha(RULER_TRACK_ALPHA)
}

/// The arrangement's bar ruler: the header's ink, see-through, so the
/// lanes' ground and a theme's backdrop show through it. Ty: *"it kind of
/// blends with the rest of the menus right now instead of seeming like part
/// of the arrangement window"* — it was the header's own solid ink.
pub fn timeline_ruler_ink(p: &crate::theme::Palette) -> Color {
    p.panel_header.with_alpha(TIMELINE_RULER_ALPHA)
}

/// About half: the bar numbers stay on something, the lanes show through.
const TIMELINE_RULER_ALPHA: u8 = 0x70;

/// How much of the groove is there: a little over half.
const RULER_TRACK_ALPHA: u8 = 0x8c;

/// The little flag on the time marker's stem.
const MARKER_FLAG_WIDTH: f32 = 6.0;
const MARKER_FLAG_HEIGHT: f32 = 5.0;

/// One horizontal bar per channel, with the peak-hold marker over it.
fn draw_meter(
    scene: &mut Scene,
    theme: &Theme,
    meter: Rect,
    view: &TransportView,
    meters: &[Meter; 2],
) {
    if meter.is_empty() {
        return;
    }
    let p = &theme.palette;
    let box_ = meter.inset(meter.height * 0.25);
    fill_rect(scene, box_, p.grid_line);
    if !view.available || box_.is_empty() {
        return;
    }

    let gap = 1.0;
    let lane = ((box_.height - gap) / 2.0).max(0.0);
    for (index, channel) in meters.iter().enumerate() {
        let y = box_.y + index as f32 * (lane + gap);
        // Each zone in its own colour along the bar, so a level crossing
        // into amber or red shows where it crossed (`transport::meter_zone`).
        for (from, to, zone) in crate::transport::meter_segments(channel.level_db) {
            fill_rect(
                scene,
                Rect::new(
                    box_.x + box_.width * from,
                    y,
                    box_.width * (to - from),
                    lane,
                ),
                p.meter_zone(zone),
            );
        }

        // The hold line in the colour of the level it holds: red only when
        // what it holds was in the red (a user's report, 2026-12-07: *"the
        // peak-hold line looks red at every level"*).
        let hold = meter_fill(channel.hold_db);
        if hold > 0.0 {
            fill_rect(
                scene,
                Rect::new(box_.x + box_.width * hold - 1.0, y, 1.0, lane),
                p.meter_zone(crate::transport::meter_zone(channel.hold_db)),
            );
        }
    }

    // How busy the audio thread is, under the lanes: the meter's green, its
    // red from three quarters of each buffer on, where a click is near. And
    // a red mark once any buffer was lost, until Settings clears the count
    // — which says whose they were.
    if let Some(load) = view.audio_load {
        let strip = crate::transport::load_strip(meter);
        let colour = if load >= 0.75 { p.meter_peak } else { p.meter };
        fill_rect(
            scene,
            Rect::new(
                strip.x,
                strip.y,
                strip.width * load.clamp(0.0, 1.0),
                strip.height,
            ),
            colour,
        );
    }
    if view.audio_dropouts > 0 {
        fill_rect(scene, crate::transport::dropout_mark(meter), p.meter_peak);
    }
}

/// The piano roll (TDD §16.4).
///
/// Four layers, drawn back to front: the row shading, the grid lines, the
/// notes, the playhead. §16.4 wants those on independent invalidation so a
/// moving playhead does not redirty note geometry; today they share a frame and
/// the split lives in `WidgetTree`'s bounds, which is where it will be applied
/// when the roll is big enough for it to pay.
///
/// **Only the visible window is built.** `visible_ticks` and `visible_keys`
/// bound every loop here. The note scan is still linear in the clip's note
/// count — filtering, not indexing — which is honest for the sizes this opens
/// today and is the first thing to change when it is not.
pub fn draw_piano_roll(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &RollChrome<'_>,
    backdrop: Option<Section<'_>>,
) {
    let p = &theme.palette;
    let l = &chrome.layout;
    let v = &chrome.view;
    let grid = l.grid;

    if grid.is_empty() {
        return;
    }
    fill_rect(scene, grid, p.panel);

    let keys = visible_keys(v, grid);
    let ticks = visible_ticks(v, grid);

    // Row shading: the accidentals sit a shade back, which is what makes an
    // octave countable without a line for every one of them. A clip across
    // a key change is shaded a column per key (#59).
    let columns = crate::canvas::roll_scale_columns(v, grid, chrome.scale, chrome.scale_spans);
    for key in keys.clone() {
        // Snapped to whole pixels, and the same rectangle the keyboard and the
        // notes are drawn in — see `canvas::key_row`. Measuring the three in
        // three places is how they came to disagree by a pixel, which is what
        // "inconsistant sizing on the notes" looked like.
        let key_u8 = key.clamp(0, 127) as u8;
        let row = crate::canvas::key_row(v, grid, key_u8);
        // One decision, `canvas::row_shade`: a key the instrument cannot play
        // first ("nothing here sounds" beats anything else a row could say,
        // and a kit's dead rows fall on naturals and accidentals alike); then
        // the song's key, which replaces the black-key stripes while it is on;
        // then the stripes, in the piano view only.
        for &(left, right, scale) in &columns {
            let ink = match crate::canvas::row_shade(
                key_u8,
                chrome.key_map.plays(key_u8),
                chrome.key_style,
                scale,
            ) {
                crate::canvas::RowShade::Dead => Some(p.row_dead),
                crate::canvas::RowShade::OutOfScale => Some(p.row_out_of_scale),
                crate::canvas::RowShade::Root => Some(p.row_scale_root),
                crate::canvas::RowShade::Accidental => Some(p.row_accidental),
                crate::canvas::RowShade::Plain => None,
            };
            if let Some(ink) = ink {
                let column = Rect::new(left, row.y, right - left, row.height);
                fill_rect(scene, column.intersection(&grid), ink);
            }
        }
        // A stronger line under every C.
        if key % 12 == 0 {
            fill_rect(
                scene,
                Rect::new(grid.x, row.bottom() - 1.0, grid.width, 1.0).intersection(&grid),
                p.grid_line_strong,
            );
        }
    }

    // The theme's picture, over the row shading and under the lines.
    draw_backdrop(scene, grid, backdrop);

    // Past the clip's end, before the lines so the grid still reads through
    // it: nothing written out here sounds. See `canvas::roll_past_end`.
    if let Some(length) = chrome.clip_length
        && let Some(rect) = crate::canvas::roll_past_end(v, grid, length)
    {
        fill_rect(scene, rect, p.row_dead);
    }

    // Vertical lines, in **three** levels, drawn faintest first so the
    // stronger one wins wherever they land on the same tick.
    //
    // Both halves of "it's hard to tell the time" are here. The levels used to
    // be two — subdivisions and beats shared one ink, so the grid was a comb
    // with nothing to count by — and the finest level used to be the *snap*,
    // so setting the snap to bars emptied the bar. The grid is the ruler you
    // read the time off; the snap is where a note may land. See
    // [`subdivision_unit`](crate::canvas::subdivision_unit).
    // Bars, groups and beats where the song's meter puts them, in the clip's
    // own ticks; the subdivisions from each bar line, so they meet it in any
    // signature.
    let meter = chrome.meter;
    let sub = crate::canvas::subdivision_unit(v.snap);
    let wide = |unit: Tick| (unit as f32) * v.pixels_per_tick >= 4.0;
    if wide(sub) {
        for tick in meter.fine_lines(ticks.clone(), sub) {
            let x = tick_to_x(v, grid, tick).floor();
            fill_rect(
                scene,
                Rect::new(x, grid.y, 1.0, grid.height).intersection(&grid),
                p.grid_line_sub,
            );
        }
    }
    let beats_shown = wide(meter.beat_ticks_at(ticks.start.max(0)));
    for (tick, line) in crate::canvas::clip_meter_lines(meter.meter(), meter.start(), ticks.clone())
    {
        let colour = match line {
            fontelle_types::MeterLine::Bar(_) => p.grid_line_strong,
            fontelle_types::MeterLine::Group | fontelle_types::MeterLine::Beat => {
                // Lines closer together than a few pixels are a grey wash,
                // not a grid.
                if !beats_shown {
                    continue;
                }
                p.grid_line
            }
        };
        let x = tick_to_x(v, grid, tick).floor();
        fill_rect(
            scene,
            Rect::new(x, grid.y, 1.0, grid.height).intersection(&grid),
            colour,
        );
    }

    // The onion skin: other instruments' notes, behind this one's. Faint and
    // outlined, so a ghost under a real note never reads as the real note —
    // which is the one thing an onion skin must not do.
    for ghost in chrome.ghosts {
        let key = i32::from(ghost.key);
        if !keys.contains(&key) {
            continue;
        }
        if ghost.start + ghost.length < ticks.start || ghost.start > ticks.end {
            continue;
        }
        let x0 = tick_to_x(v, grid, ghost.start);
        let x1 = tick_to_x(v, grid, ghost.start + ghost.length);
        let row = crate::canvas::key_row(v, grid, ghost.key);
        let block = Rect::new(x0, row.y, (x1 - x0).max(1.0), row.height).intersection(&grid);
        if block.is_empty() {
            continue;
        }
        let mut colour = ghost.color;
        colour[3] = GHOST_ALPHA;
        let outline = rounded(block.inset(1.0), 2.0);
        scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            Color(colour).to_peniko(),
            None,
            &outline,
        );
        colour[3] = GHOST_EDGE_ALPHA;
        scene.stroke(
            &Stroke::new(1.0),
            Affine::IDENTITY,
            Color(colour).to_peniko(),
            None,
            &outline,
        );
    }

    // A vocal track's phrases, behind its notes.
    if let Some(vocal) = &chrome.vocal {
        vocal::draw_phrase_bands(scene, theme, v, grid, vocal);
    }

    // Notes.
    for (id, note) in chrome.notes.iter() {
        // A note with a **path** is one ribbon through its points — flat
        // where it holds, slanted where it slides — so a slide reads as the
        // note going somewhere rather than as a second note
        // (`docs/note-paths-plan.md` §4).
        if note.has_path() {
            if note.start + note.length < ticks.start || note.start > ticks.end {
                continue;
            }
            let selected = chrome.selection.contains(&id);
            let fill = if selected {
                p.note_selected
            } else if chrome.key_map.plays(note.key) {
                p.note
            } else {
                p.note_silent
            };
            draw_note_path(scene, v, grid, note, fill, selected, p);
            continue;
        }
        let key = i32::from(note.key);
        if !keys.contains(&key) {
            continue;
        }
        if note.start + note.length < ticks.start || note.start > ticks.end {
            continue;
        }
        let x0 = tick_to_x(v, grid, note.start);
        let x1 = tick_to_x(v, grid, note.start + note.length);
        let row = crate::canvas::key_row(v, grid, note.key);
        let block = Rect::new(
            x0,
            row.y,
            // Always at least a pixel wide: a note too short to see is still a
            // note, and one that vanishes at low zoom cannot be clicked to
            // find out why.
            (x1 - x0).max(1.0),
            row.height,
        )
        .intersection(&grid);
        if block.is_empty() {
            continue;
        }
        let selected = chrome.selection.contains(&id);
        // A note on a key the instrument cannot play is still a note — it can
        // be selected, moved and heard the moment the instrument changes — so
        // it is drawn quietly rather than not at all. Selection wins: what you
        // have hold of has to be visible whether or not it sounds.
        let fill = if selected {
            p.note_selected
        } else if chrome.key_map.plays(note.key) {
            p.note
        } else {
            p.note_silent
        };
        if note.slide {
            // A **slide note** is drawn as the ramp it is: a wedge rising from
            // the bottom of its lane to the top at the pitch it lands on. It
            // has to look different from a note, because it is not one — it
            // starts no voice, it bends whatever is sounding. FL draws the
            // same shape for the same reason.
            let mut wedge = BezPath::new();
            wedge.move_to(Point::new(block.x as f64, block.bottom() as f64 - 0.5));
            wedge.line_to(Point::new(block.right() as f64, block.y as f64 + 0.5));
            wedge.line_to(Point::new(
                block.right() as f64,
                block.bottom() as f64 - 0.5,
            ));
            wedge.close_path();
            scene.fill(
                Fill::NonZero,
                Affine::IDENTITY,
                fill.to_peniko(),
                None,
                &wedge,
            );
            continue;
        }
        // A muted note is hollow: its outline and nothing in it, so it is
        // plainly still there and plainly not playing — FL draws mute the
        // same way (`docs/roll-tools-plan.md` §4.3).
        if note.muted {
            stroke_rect_rounded(scene, block.inset(1.0), 2.0, 1.0, fill);
            continue;
        }
        scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            fill.to_peniko(),
            None,
            &rounded(block.inset(0.5), 2.0),
        );
    }

    // Where two notes on one key overlap, a faint cross-hatch over the
    // stretch they share: drawn as one block, the second strike was
    // invisible (Ty, 2026-10-20: *"add subtle cross pattern showing when
    // notes overlap in the piano roll"*).
    for (key, from, to) in crate::canvas::note_overlaps(chrome.notes) {
        if !keys.contains(&i32::from(key)) || to < ticks.start || from > ticks.end {
            continue;
        }
        let row = crate::canvas::key_row(v, grid, key);
        let x0 = tick_to_x(v, grid, from);
        let x1 = tick_to_x(v, grid, to);
        let r = Rect::new(x0, row.y, (x1 - x0).max(1.0), row.height)
            .inset(1.0)
            .intersection(&grid)
            .clamped();
        if r.is_empty() {
            continue;
        }
        draw_cross_hatch(scene, r, p.window.with_alpha(0x48));
    }

    // Its words in the notes, what they were sung as, the sung pitch.
    if let Some(vocal) = &chrome.vocal {
        vocal::draw_pitch_line(scene, theme, v, grid, vocal);
        vocal::draw_note_expression(scene, theme, v, grid, chrome.notes, chrome.selection, vocal);
        vocal::draw_vocal_overlay(
            scene,
            theme,
            labels,
            v,
            grid,
            chrome.notes,
            chrome.selection,
            vocal,
        );
        vocal::draw_engine_chip(scene, theme, labels, vocal);
    }

    // The take being recorded, over the notes that are already there and in
    // the record colour, so that what is landing can be told from what has
    // landed — *"so you can be sure it is indeed recording it."* A held key
    // arrives here drawn out to the playhead, and grows with it.
    for take in chrome.recording {
        let key = i32::from(take.key);
        if !keys.contains(&key) {
            continue;
        }
        if take.start + take.length < ticks.start || take.start > ticks.end {
            continue;
        }
        let x0 = tick_to_x(v, grid, take.start);
        let x1 = tick_to_x(v, grid, take.start + take.length);
        let row = crate::canvas::key_row(v, grid, take.key);
        // Never nothing: the instant a key goes down its note is a sliver
        // rather than absent, the rule the arrangement's take band follows.
        let block = Rect::new(x0, row.y, (x1 - x0).max(2.0), row.height).intersection(&grid);
        if block.is_empty() {
            continue;
        }
        let shape = rounded(block.inset(1.0), 2.0);
        scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            p.meter_peak.to_peniko(),
            None,
            &shape,
        );
        scene.stroke(
            &Stroke::new(1.0),
            Affine::IDENTITY,
            p.accent.to_peniko(),
            None,
            &shape,
        );
    }

    // The time marker first, so the playhead sitting on it is what you see.
    if let Some(tick) = chrome.marker_tick {
        let x = tick_to_x(v, grid, tick);
        if x >= grid.x && x <= grid.right() {
            fill_rect(scene, Rect::new(x, grid.y, 1.0, grid.height), p.accent);
        }
    }

    if let Some(tick) = chrome.playhead_tick {
        let x = tick_to_x(v, grid, tick);
        if x >= grid.x && x <= grid.right() {
            fill_rect(
                scene,
                Rect::new(x - 1.0, grid.y, 2.0, grid.height),
                p.playhead,
            );
        }
    }

    // The selection box, over the notes and under nothing.
    if let Some(box_) = chrome.marquee {
        let box_ = box_.intersection(&grid);
        if !box_.is_empty() {
            fill_rect(scene, box_, p.selection);
            scene.stroke(
                &Stroke::new(1.0),
                Affine::IDENTITY,
                p.accent.to_peniko(),
                None,
                &KRect::new(
                    box_.x as f64,
                    box_.y as f64,
                    box_.right() as f64,
                    box_.bottom() as f64,
                ),
            );
        }
    }

    // The cut tool, over the notes it is about to cut and under the chrome.
    // **Two marks, and they say two different things** — the arrangement's
    // rule, and now the roll's:
    //
    // > *"it would be nice when im cutting in the piano roll it drew the
    // > line that cut the notes i was cutting with the cut tool to visualize
    // > it cleanly."*
    //
    // The stroke is the gesture — where the hand went — drawn faint, because
    // it is feedback that the drag is happening and nothing more. The bright
    // marks are the *cuts*: one across each note the stroke crosses, at the
    // tick `slice_cuts` will divide it on. The roll drew the stroke alone,
    // which on a diagonal through a chord left the reader working out which
    // notes were in it and where each would part.
    if let Some((from, to)) = chrome.slice {
        let mut line = BezPath::new();
        line.move_to(Point::new(from.0 as f64, from.1 as f64));
        line.line_to(Point::new(to.0 as f64, to.1 as f64));
        scene.push_layer(
            Fill::NonZero,
            BlendMode::default(),
            1.0,
            Affine::IDENTITY,
            &KRect::new(
                grid.x as f64,
                grid.y as f64,
                grid.right() as f64,
                grid.bottom() as f64,
            ),
        );
        scene.stroke(
            &Stroke::new(1.0),
            Affine::IDENTITY,
            p.meter_peak.with_alpha(0x55).to_peniko(),
            None,
            &line,
        );
        for mark in crate::canvas::note_marks(v, grid, chrome.notes, from, to) {
            fill_rect(scene, mark, p.meter_peak);
            // A cap at each end, so a mark on a note whose colour is close to
            // the ink still reads as a cut rather than as a stripe.
            for y in [mark.y, mark.bottom() - 2.0] {
                fill_rect(
                    scene,
                    Rect::new(mark.x - 2.0, y, mark.width + 4.0, 2.0),
                    p.meter_peak,
                );
            }
        }
        scene.pop_layer();
    }

    draw_keyboard(
        scene,
        theme,
        labels,
        l,
        v,
        chrome.key_map,
        chrome.live_keys,
        chrome.key_style,
    );
    draw_ruler_strip(scene, theme, labels, l, v, chrome);
    draw_property_lane(scene, theme, labels, chrome);
    // A vocal roll's lane (over the notes' own when another is chosen), its
    // tabs, and the phoneme row.
    if let Some(vocal) = &chrome.vocal {
        vocal::draw_vocal_lane(
            scene,
            theme,
            labels,
            &chrome.view,
            chrome.layout.grid,
            chrome.layout.velocity,
            chrome.layout.velocity_keys,
            vocal,
        );
        vocal::draw_vocal_tabs(scene, theme, labels, vocal);
        vocal::draw_note_button(scene, theme, labels, vocal);
        vocal::draw_pitch_button(scene, theme, labels, vocal);
        vocal::draw_phoneme_row(scene, theme, labels, vocal);
    }
    draw_chord_ghosts(scene, theme, chrome);
    draw_roll_toolbar(scene, theme, labels, chrome);
    if let Some(strip) = &chrome.chords.strip {
        draw_chord_strip(scene, theme, labels, strip);
    }
    draw_lane_menu(scene, theme, labels, chrome);
    draw_tools_panel(scene, theme, labels, chrome);
    // Last, over the roll's own chrome, so the mark is not drawn under the
    // keyboard or the ruler — the same place the arrangement's is drawn.
    draw_focus_edge(scene, theme, chrome.layout.frame, chrome.focused);
}

/// One tool's dialog. **Last, over everything**, for the reason the lane menu
/// is: it is not part of the layout it covers.
fn draw_tools_panel(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &RollChrome<'_>) {
    use crate::canvas::{ToolControl, ToolRow};
    let Some(panel) = chrome.tools_panel else {
        return;
    };
    if panel.frame.is_empty() {
        return;
    }
    let p = &theme.palette;
    let m = &theme.metrics;
    fill_rect_rounded(scene, panel.frame, m.corner_radius, p.border);
    fill_rect_rounded(
        scene,
        panel.frame.inset(1.0),
        m.corner_radius,
        p.panel_header,
    );

    // The title: whose settings these are and what they act on — and the
    // handle the dialog is dragged by.
    if !panel.title.is_empty()
        && let Some(text) = labels.get(&panel.title_text)
    {
        draw_text_clipped(
            scene,
            text,
            panel.title,
            panel.title.x + m.panel_padding.min(panel.title.width),
            panel.title.y + (panel.title.height - text.height) / 2.0,
            p.text_muted,
        );
    }

    let middle = |text: &TextLayout, r: Rect| r.y + (r.height - text.height) / 2.0;
    for (row, rect) in &panel.rows {
        if rect.is_empty() {
            continue;
        }
        let inset = m.panel_padding.min(rect.width);
        let label = chrome.tools.label(*row);
        match chrome.tools.control(*row) {
            // A button reads as one: a frame, its name in the middle, and
            // Apply in the accent because it is the one that writes.
            ToolControl::Button => {
                let apply = *row == ToolRow::Apply;
                let ground = if apply {
                    p.accent.with_alpha(0x50)
                } else {
                    p.panel
                };
                fill_rect_rounded(scene, rect.inset(1.0), m.corner_radius, ground);
                if apply {
                    stroke_rect_rounded(scene, rect.inset(1.0), m.corner_radius, 1.0, p.accent);
                }
                if let Some(text) = labels.get(&label) {
                    draw_text_clipped(
                        scene,
                        text,
                        *rect,
                        rect.x + (rect.width - text.width) / 2.0,
                        middle(text, *rect),
                        p.text,
                    );
                }
            }
            ToolControl::Pattern => {
                if let Some(text) = labels.get(&label) {
                    draw_text_clipped(
                        scene,
                        text,
                        *rect,
                        rect.x + inset,
                        middle(text, *rect),
                        p.text,
                    );
                }
                let pattern = chrome.tools.chop.pattern;
                for (i, cell) in crate::canvas::pattern_cells(*rect, chrome.tools.chop.pattern_len)
                    .iter()
                    .enumerate()
                {
                    if pattern & (1 << i) != 0 {
                        fill_rect_rounded(scene, *cell, 2.0, p.accent);
                    } else {
                        stroke_rect_rounded(scene, *cell, 2.0, 1.0, p.border);
                    }
                }
            }
            // `‹ value ›`: arrows that say the value can be stepped, which
            // the old dialog left to be guessed (`docs/roll-tools-plan.md`
            // U1).
            ToolControl::Steps => {
                if let Some(text) = labels.get(&label) {
                    draw_text_clipped(
                        scene,
                        text,
                        *rect,
                        rect.x + inset,
                        middle(text, *rect),
                        p.text,
                    );
                }
                let (back, value, forward) = crate::canvas::step_arrows(*rect);
                for (glyph, at) in [("\u{2039}", back), ("\u{203a}", forward)] {
                    if let Some(text) = labels.get(glyph) {
                        draw_text_clipped(
                            scene,
                            text,
                            at,
                            at.x + (at.width - text.width) / 2.0,
                            middle(text, at),
                            p.text_muted,
                        );
                    }
                }
                if let Some(text) = labels.get(&chrome.tools.value(*row)) {
                    draw_text_clipped(
                        scene,
                        text,
                        value,
                        value.x + (value.width - text.width) / 2.0,
                        middle(text, value),
                        p.accent,
                    );
                }
            }
        }
    }
}

/// The lane chip's drop-down. **Last, over everything**, which is what a menu
/// is: it is not part of the layout it covers.
fn draw_lane_menu(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &RollChrome<'_>) {
    let Some(menu) = chrome.lane_menu else { return };
    if menu.frame.is_empty() {
        return;
    }
    let p = &theme.palette;
    let m = &theme.metrics;
    // A shadow would be better and needs a blur; a border against the panel's
    // own ground is enough to read as "in front of", which is the job.
    fill_rect_rounded(scene, menu.frame, m.corner_radius, p.border);
    fill_rect_rounded(
        scene,
        menu.frame.inset(1.0),
        m.corner_radius,
        p.panel_header,
    );

    for (property, rect) in &menu.items {
        if rect.is_empty() {
            continue;
        }
        let on = *property == chrome.lane_property;
        if on {
            fill_rect_rounded(scene, *rect, m.corner_radius, p.accent);
        }
        let Some(text) = labels.get(property.label()) else {
            continue;
        };
        draw_text_clipped(
            scene,
            text,
            *rect,
            rect.x + m.panel_padding.min(rect.width),
            rect.y + (rect.height - text.height) / 2.0,
            if on { p.panel } else { p.text },
        );
    }
}

/// How solid a ghosted note is, and its edge.
///
/// Faint enough that the grid still reads through it, strong enough to see the
/// shape of a chord under a melody.
const GHOST_ALPHA: u8 = 0x33;
const GHOST_EDGE_ALPHA: u8 = 0x88;

/// The property lane under the grid (§16.5's note property lanes).
///
/// One bar per note, at the note's own x, so a phrase's dynamics — or its
/// panning, or its tuning — are read straight down from the notes that make
/// them. Which property is showing is the toolbar's chip; the lane itself only
/// has to know that a *bipolar* property grows from the middle of the strip and
/// a quantity grows from the floor.
fn draw_property_lane(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &RollChrome<'_>) {
    let p = &theme.palette;
    let lane = chrome.layout.velocity;
    if lane.is_empty() {
        return;
    }
    let v = &chrome.view;
    let property = chrome.lane_property;
    fill_rect(scene, chrome.layout.velocity_keys, p.panel_header);
    fill_rect(scene, lane, p.row_accidental);
    // A line at the top of the lane, so it reads as its own strip rather than
    // as more grid, and a grip in the middle of it so it is visibly the thing
    // you drag to make the lane taller.
    fill_rect(
        scene,
        Rect::new(
            chrome.layout.velocity_keys.x,
            lane.y,
            chrome.layout.frame.width,
            1.0,
        ),
        p.border,
    );
    let grip = chrome.layout.lane_grip;
    if !grip.is_empty() {
        let width = (grip.width * 0.08).clamp(16.0, 60.0);
        fill_rect_rounded(
            scene,
            Rect::new(
                grip.x + (grip.width - width) / 2.0,
                grip.y + (grip.height - 2.0).max(0.0) / 2.0,
                width,
                2.0,
            ),
            1.0,
            p.text_muted,
        );
    }
    if let Some(text) = labels.get(property.label()) {
        draw_text_clipped(
            scene,
            text,
            chrome.layout.velocity_keys,
            chrome.layout.velocity_keys.x + 4.0,
            chrome.layout.velocity_keys.y + 4.0,
            p.text_muted,
        );
    }

    // The line a bar grows from — half-way for pan and tuning, the floor for a
    // quantity — so an eye can read a value's sign without counting pixels.
    let baseline = lane_baseline_y(property, lane);
    fill_rect(
        scene,
        Rect::new(lane.x, baseline.min(lane.bottom() - 1.0), lane.width, 1.0),
        p.grid_line,
    );

    let ticks = visible_ticks(v, chrome.layout.grid);
    for (id, note) in chrome.notes.iter() {
        if note.start + note.length < ticks.start || note.start > ticks.end {
            continue;
        }
        let x = tick_to_x(v, chrome.layout.grid, note.start);
        let value = lane_y_of_value(property, lane, property.of(note));
        // From the baseline to the value, whichever way round they are: a pan
        // of -40 is a bar hanging below the centre line, not an invisible one.
        let (top, height) = if value <= baseline {
            (value, baseline - value)
        } else {
            (baseline, value - baseline)
        };
        let bar = Rect::new(x, top, 3.0, height.max(2.0)).intersection(&lane);
        if bar.is_empty() {
            continue;
        }
        let selected = chrome.selection.contains(&id);
        fill_rect(scene, bar, if selected { p.note_selected } else { p.note });
    }
    // An open tool's notes as it would leave them, their values beside the
    // ones there now in the accent — Levels and Humanize change nothing the
    // grid can show (`docs/roll-tools-plan.md` §3.5).
    for note in &chrome.chords.previews {
        if note.start + note.length < ticks.start || note.start > ticks.end {
            continue;
        }
        let x = tick_to_x(v, chrome.layout.grid, note.start) + 4.0;
        let value = lane_y_of_value(property, lane, property.of(note));
        let (top, height) = if value <= baseline {
            (value, baseline - value)
        } else {
            (baseline, value - baseline)
        };
        let bar = Rect::new(x, top, 3.0, height.max(2.0)).intersection(&lane);
        if !bar.is_empty() {
            fill_rect(scene, bar, p.accent);
        }
    }
}

/// The toolbar: the tools, the snap chip, the zooms.
///
/// The answer to "I cannot see what this can do". Every one of them has a
/// keyboard shortcut too, and the shortcut is what a person ends up using —
/// but only after they have found out it exists.
/// The chord under the strip's pointer, ghosted where it would be written:
/// in the accent, over the notes, so it reads as *this, if you click*.
fn draw_chord_ghosts(scene: &mut Scene, theme: &Theme, chrome: &RollChrome<'_>) {
    let grid = chrome.layout.grid;
    for fleck in &chrome.chords.flecks {
        if !grid.contains(fleck.x, fleck.y) {
            continue;
        }
        let r = Rect::new(
            fleck.x - fleck.width / 2.0,
            fleck.y - fleck.height / 2.0,
            fleck.width,
            fleck.height,
        );
        let [r_, g, b, a] = fleck.colour;
        // The flash glows: a soft, wider wash of its light round the line,
        // so it reads as light going out rather than a bar shrinking.
        if fleck.kind == crate::canvas::FleckKind::Flash {
            for (spread, share) in [(8.0, 0.06), (6.0, 0.08), (4.0, 0.1), (2.0, 0.14)] {
                let halo = r.inset(-spread).intersection(&grid).clamped();
                let alpha = (f32::from(a) * share) as u8;
                fill_rect_rounded(
                    scene,
                    halo,
                    halo.height.min(halo.width) / 2.0,
                    Color::rgba(r_, g, b, alpha),
                );
            }
        }
        fill_rect_rounded(scene, r, fleck.size / 2.0, Color::rgba(r_, g, b, a));
    }
    // A candidate key previewed: its outsiders ringed, so the why is seen.
    if let Some(mask) = chrome.chords.outline_outside {
        for note in chrome.notes.values() {
            if mask & (1 << (note.key % 12)) != 0 {
                continue;
            }
            let row = crate::canvas::key_row(&chrome.view, grid, note.key);
            let x0 = crate::canvas::tick_to_x(&chrome.view, grid, note.start);
            let x1 = crate::canvas::tick_to_x(&chrome.view, grid, note.start + note.length);
            let r = Rect::new(x0, row.y, (x1 - x0).max(3.0), row.height)
                .intersection(&grid)
                .clamped();
            if !r.is_empty() {
                stroke_rect_rounded(scene, r, 2.0, 2.0, theme.palette.meter_peak);
            }
        }
    }
    // What an open tool changes or removes, dimmed under its ghosts: a veil
    // of the grid's own ground over the note and its outline kept, so before
    // and after read at a glance (`docs/roll-tools-plan.md` §3.5).
    for id in &chrome.chords.dimmed {
        let Some(note) = chrome.notes.get(*id) else {
            continue;
        };
        let row = crate::canvas::key_row(&chrome.view, grid, note.key);
        let x0 = crate::canvas::tick_to_x(&chrome.view, grid, note.start);
        let x1 = crate::canvas::tick_to_x(&chrome.view, grid, note.start + note.length);
        let r = Rect::new(x0, row.y, (x1 - x0).max(3.0), row.height)
            .inset(1.0)
            .intersection(&grid)
            .clamped();
        if r.is_empty() {
            continue;
        }
        fill_rect_rounded(scene, r, 2.0, theme.palette.panel.with_alpha(0xC0));
        stroke_rect_rounded(scene, r, 2.0, 1.0, theme.palette.note.with_alpha(0x90));
    }
    // A ghost the view cannot show — a transpose up an octave from the top
    // of the screen — is pointed at from the edge it went past (§3.5, U4).
    // Only one whose time is on screen: a ghost off to the side is not
    // "above" or "below" anything the eye can follow.
    let (mut above, mut below) = (None::<f32>, None::<f32>);
    for ghost in &chrome.chords.ghosts {
        let row = crate::canvas::key_row(&chrome.view, grid, ghost.key);
        let x = crate::canvas::tick_to_x(&chrome.view, grid, ghost.start);
        if x < grid.x || x > grid.right() {
            continue;
        }
        let x = x.clamp(grid.x + 8.0, (grid.right() - 8.0).max(grid.x + 8.0));
        if row.bottom() <= grid.y {
            above.get_or_insert(x);
        } else if row.y >= grid.bottom() {
            below.get_or_insert(x);
        }
    }
    for (x, up) in above
        .map(|x| (x, true))
        .into_iter()
        .chain(below.map(|x| (x, false)))
    {
        let (tip, base) = if up {
            (grid.y + 2.0, grid.y + 10.0)
        } else {
            (grid.bottom() - 2.0, grid.bottom() - 10.0)
        };
        let mut arrow = BezPath::new();
        arrow.move_to((x as f64, tip as f64));
        arrow.line_to((x as f64 - 7.0, base as f64));
        arrow.line_to((x as f64 + 7.0, base as f64));
        arrow.close_path();
        scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            theme.palette.accent.to_peniko(),
            None,
            &arrow,
        );
    }
    for ghost in &chrome.chords.ghosts {
        let row = crate::canvas::key_row(&chrome.view, grid, ghost.key);
        let x0 = crate::canvas::tick_to_x(&chrome.view, grid, ghost.start);
        let x1 = crate::canvas::tick_to_x(&chrome.view, grid, ghost.start + ghost.length);
        let r = Rect::new(x0, row.y, (x1 - x0).max(3.0), row.height)
            .inset(1.0)
            .intersection(&grid)
            .clamped();
        if r.is_empty() {
            continue;
        }
        fill_rect_rounded(scene, r, 2.0, theme.palette.accent.with_alpha(0x60));
        stroke_rect_rounded(scene, r, 2.0, 1.0, theme.palette.accent);
    }
}

/// Diagonal lines both ways across `r`, clipped to it, `HATCH` apart.
fn draw_cross_hatch(scene: &mut Scene, r: Rect, ink: Color) {
    const HATCH: f64 = 7.0;
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(r.x as f64, r.y as f64, r.right() as f64, r.bottom() as f64),
    );
    let (x, y, w, h) = (r.x as f64, r.y as f64, r.width as f64, r.height as f64);
    let mut lines = BezPath::new();
    let mut at = -h;
    while at < w + h {
        lines.move_to(Point::new(x + at, y));
        lines.line_to(Point::new(x + at + h, y + h));
        lines.move_to(Point::new(x + at + h, y));
        lines.line_to(Point::new(x + at, y + h));
        at += HATCH;
    }
    scene.stroke(
        &Stroke::new(1.0),
        Affine::IDENTITY,
        ink.to_peniko(),
        None,
        &lines,
    );
    scene.pop_layer();
}

/// The smart-chord strip (`canvas::chord_strip`): its controls in a row,
/// its chips under them — the chord's name, and its job in the key small.
fn draw_chord_strip(scene: &mut Scene, theme: &Theme, labels: &Labels, strip: &ChordStripChrome) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let l = &strip.layout;
    fill_rect_rounded(scene, l.frame, m.corner_radius, p.panel);
    stroke_rect_rounded(scene, l.frame, m.corner_radius, 1.0, p.border);
    let control = |scene: &mut Scene, rect: Rect, word: &str| {
        fill_rect_rounded(scene, rect, rect.height / 2.0, p.panel_header);
        if let Some(shaped) = labels.get(word) {
            draw_text_clipped(
                scene,
                shaped,
                rect,
                rect.x + (rect.width - shaped.width) / 2.0,
                rect.y + (rect.height - shaped.height) / 2.0,
                p.text,
            );
        }
    };
    control(scene, l.mode, crate::canvas::suggest_label(strip.suggest));
    control(scene, l.extension, strip.extension.label());
    control(scene, l.voicing, strip.voicing.label());
    control(scene, l.inversion, strip.inversion.label());
    control(scene, l.type_it, crate::canvas::TYPE_CHORD);
    for (i, (chip, (name, small))) in l.chips.iter().zip(&strip.captions).enumerate() {
        let hot = strip.hover == Some(i);
        fill_rect_rounded(
            scene,
            *chip,
            m.corner_radius,
            if hot { p.accent } else { p.panel_header },
        );
        let ink = if hot { p.panel } else { p.text };
        let name_shaped = labels.get(name);
        let small_shaped = (!small.is_empty())
            .then(|| labels.get_small(small))
            .flatten();
        let total = name_shaped.map_or(0.0, |t| t.height) + small_shaped.map_or(0.0, |t| t.height);
        let mut y = chip.y + (chip.height - total) / 2.0;
        if let Some(t) = name_shaped {
            draw_text_clipped(
                scene,
                t,
                *chip,
                chip.x + (chip.width - t.width) / 2.0,
                y,
                ink,
            );
            y += t.height;
        }
        if let Some(t) = small_shaped {
            let faint = if hot { p.panel } else { p.text_muted };
            draw_text_clipped(
                scene,
                t,
                *chip,
                chip.x + (chip.width - t.width) / 2.0,
                y,
                faint,
            );
        }
    }
}

fn draw_roll_toolbar(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &RollChrome<'_>) {
    let p = &theme.palette;
    let m = &theme.metrics;
    if chrome.layout.toolbar.is_empty() {
        return;
    }
    fill_rect(scene, chrome.layout.toolbar, p.panel_header);

    let ghost_caption = if chrome.ghost_caption.is_empty() {
        chrome.ghost_filter.label()
    } else {
        chrome.ghost_caption.clone()
    };
    let lane_caption = crate::canvas::lane_caption(chrome.lane_property);
    let snap_caption = crate::canvas::snap_caption(chrome.snap);
    let tools_caption = crate::canvas::tools_caption();
    let scale_caption = crate::canvas::scale_caption(chrome.key);
    let root_caption = crate::canvas::root_caption(chrome.key_root);
    for (control, rect) in &chrome.toolbar.items {
        if rect.is_empty() {
            continue;
        }
        let on = match control {
            RollControl::Tool(tool) => *tool == chrome.tool,
            RollControl::Velocity => !chrome.layout.velocity.is_empty(),
            RollControl::Ghost => chrome.ghost_filter != GhostFilter::Off,
            RollControl::Tools => chrome.tools_panel.is_some(),
            RollControl::Scale => chrome.key.is_some(),
            RollControl::Chords => chrome.chords.smart,
            RollControl::Lock => chrome.chords.locked,
            RollControl::Follow => chrome.follow,
            _ => false,
        };
        // The three read-out chips always carry their frame, whether or not
        // anything is hovering them. Reported as *"I don't see snap controls
        // right now"* — the snap chip was there the whole time, sitting in the
        // toolbar as the bare word "1/16" between "Del" and "-", which reads
        // as a label rather than as something to press. This is the same
        // reasoning that put a caret on the lane chip.
        let is_chip = matches!(
            control,
            RollControl::Snap
                | RollControl::Lane
                | RollControl::Ghost
                | RollControl::Keys
                | RollControl::Tools
                | RollControl::Root
                | RollControl::Scale
                | RollControl::Chords
                | RollControl::Lock
        );
        if on || is_chip || chrome.hover == Some(*control) {
            fill_rect_rounded(
                scene,
                *rect,
                m.corner_radius,
                if on {
                    p.accent
                } else if chrome.hover == Some(*control) {
                    p.border
                } else {
                    p.panel
                },
            );
        }
        let ink = if on { p.panel } else { p.text };
        // A verb draws its glyph; a read-out draws its value. See
        // `RollControl::icon` for why that is the whole rule.
        if let Some(icon) = control.icon() {
            draw_icon(scene, icon, rect.inset(rect.height * 0.24), ink);
            continue;
        }
        // The snap and lane chips say which division and which property are
        // live rather than their own names: the state is the useful half.
        let caption = match control {
            RollControl::Snap => &snap_caption,
            RollControl::Lane => &lane_caption,
            RollControl::Ghost => &ghost_caption,
            // The chip says which view the strip is in, the way the snap chip
            // says which division is on.
            RollControl::Keys => chrome.key_style.label(),
            RollControl::Tools => &tools_caption,
            RollControl::Scale => &scale_caption,
            RollControl::Root => &root_caption,
            other => other.label(),
        };
        let Some(text) = labels.get(caption) else {
            continue;
        };
        draw_text_clipped(
            scene,
            text,
            *rect,
            rect.x + ((rect.width - text.width) / 2.0).max(1.0),
            rect.y + (rect.height - text.height) / 2.0,
            ink,
        );
    }
}

// --------------------------------------------------------- the sidebar ---

/// A panel's ground, header strip and border — the three things every docked
/// panel has and none of them is worth writing twice.
fn draw_panel_frame(scene: &mut Scene, theme: &Theme, panel: &PanelLayout) {
    draw_panel_frame_with(scene, theme, panel, None);
}

/// A panel's ground, its header, its section picture over both, and its
/// border. The body and the header are filled apart, not one over the
/// other, so a see-through theme's header is as see-through as its body.
fn draw_panel_frame_with(
    scene: &mut Scene,
    theme: &Theme,
    panel: &PanelLayout,
    picture: Option<Section<'_>>,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    if panel.frame.is_empty() {
        return;
    }
    let r = m.corner_radius as f64;
    let frame = rounded(panel.frame, m.corner_radius);
    let f = panel.frame;
    if panel.header.is_empty() {
        scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            p.panel.to_peniko(),
            None,
            &frame,
        );
    } else {
        let h = panel.header;
        scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            p.panel_header.to_peniko(),
            None,
            &RoundedRect::from_rect(
                KRect::new(h.x as f64, h.y as f64, h.right() as f64, h.bottom() as f64),
                RoundedRectRadii::new(r, r, 0.0, 0.0),
            ),
        );
        let top = h.bottom().min(f.bottom());
        scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            p.panel.to_peniko(),
            None,
            &RoundedRect::from_rect(
                KRect::new(f.x as f64, top as f64, f.right() as f64, f.bottom() as f64),
                RoundedRectRadii::new(0.0, 0.0, r, r),
            ),
        );
    }
    draw_backdrop_rounded(scene, panel.frame, m.corner_radius, picture);
    if m.border_width > 0.0 {
        scene.stroke(
            &Stroke::new(m.border_width as f64),
            Affine::IDENTITY,
            p.border.to_peniko(),
            None,
            &frame,
        );
    }
}

/// A panel header's own caption.
fn draw_label(
    scene: &mut Scene,
    labels: &Labels,
    caption: &str,
    header: Rect,
    m: &crate::theme::Metrics,
    ink: Color,
) {
    let Some(text) = labels.get(caption) else {
        return;
    };
    draw_text_clipped(
        scene,
        text,
        header,
        header.x + m.panel_padding,
        header.y + (header.height - text.height) / 2.0,
        ink,
    );
}

/// The strip that switches the left-hand panel between its two lists.
///
/// One function, called by both, because the two lists share the strip's
/// geometry (`canvas::tab_strip`) and a strip drawn two ways would be two
/// strips.
fn draw_rack_tabs(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    tabs: &[(crate::document::RackTab, Rect)],
    showing: crate::document::RackTab,
    hover: Option<crate::document::RackTab>,
) {
    let p = &theme.palette;
    for (tab, rect) in tabs {
        if rect.is_empty() {
            continue;
        }
        let on = *tab == showing;
        // The showing tab wears the panel's own ground so it reads as part of
        // the list under it; the other wears the header's, so the strip reads
        // as two tabs rather than as a heading.
        fill_rect(scene, *rect, if on { p.panel } else { p.panel_header });
        if !on && hover == Some(*tab) {
            fill_rect(scene, *rect, p.row_accidental);
        }
        if let Some(text) = labels.get(tab.label()) {
            draw_text_clipped(
                scene,
                text,
                *rect,
                rect.x + ((rect.width - text.width) / 2.0).max(0.0),
                rect.y + (rect.height - text.height) / 2.0,
                if on { p.text } else { p.text_muted },
            );
        }
        // A line under the one that is showing — the tab mark this window
        // already uses on the editor column's tabs.
        if on {
            fill_rect(
                scene,
                Rect::new(rect.x, rect.bottom() - 2.0, rect.width, 2.0),
                p.accent,
            );
        }
    }
}

/// The prefab list (TDD §10.5) — the panel's other tab.
fn draw_prefabs(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &PrefabChrome<'_>) {
    use crate::canvas::PrefabHit;
    let p = &theme.palette;
    let l = &chrome.layout;

    draw_rack_tabs(
        scene,
        theme,
        labels,
        &l.tabs,
        crate::document::RackTab::Prefabs,
        match chrome.hover {
            Some(PrefabHit::Tab(tab)) => Some(tab),
            _ => None,
        },
    );

    let hovered = match chrome.hover {
        Some(PrefabHit::Row(index)) => Some(index),
        _ => None,
    };
    for row in &l.rows {
        let Some(prefab) = chrome.prefabs.get(row.index) else {
            continue;
        };
        if prefab.open {
            fill_rect(scene, row.frame, p.selection);
        } else if hovered == Some(row.index) {
            fill_rect(scene, row.frame, p.row_accidental);
        }
        if let Some(text) = labels.get(&prefab.name) {
            draw_text_clipped(
                scene,
                text,
                row.name,
                row.name.x + 6.0,
                row.name.y + (row.name.height - text.height) / 2.0,
                p.text,
            );
            if chrome.renaming == Some(row.index) {
                draw_rename_marks(
                    scene,
                    theme,
                    row.name,
                    row.name.x + 7.0,
                    text.width,
                    chrome.rename,
                );
            }
        }
        // How many places it is drawn in. In the muted ink and with no frame
        // around it, because it is a read-out and not a control — a boxed
        // number beside a boxed number on the rack's rows would read as a
        // second route chip.
        let caption = prefab_uses_label(prefab.uses);
        if let Some(text) = labels.get(&caption) {
            draw_text_clipped(
                scene,
                text,
                row.uses,
                row.uses.x + ((row.uses.width - text.width) / 2.0).max(0.0),
                row.uses.y + (row.uses.height - text.height) / 2.0,
                if prefab.uses == 0 {
                    p.text_muted
                } else {
                    p.text
                },
            );
        }
    }

    fill_rect_rounded(scene, l.add, theme.metrics.corner_radius, p.accent);
    if let Some(text) = labels.get(ADD_PREFAB) {
        draw_text_clipped(
            scene,
            text,
            l.add,
            l.add.x + ((l.add.width - text.width) / 2.0).max(0.0),
            l.add.y + (l.add.height - text.height) / 2.0,
            p.panel,
        );
    }
}

/// What a prefab row's count says. In one place so the window shapes exactly
/// the string the renderer will look for.
///
/// An em dash rather than "0" for a prefab drawn nowhere: a zero in a column
/// of numbers reads as a measurement, and "not used yet" is an absence.
pub fn prefab_uses_label(uses: usize) -> String {
    if uses == 0 {
        "\u{2014}".to_string()
    } else {
        uses.to_string()
    }
}

/// The caption on the prefab list's add button, in one place so the window can
/// shape exactly the string the renderer will look for.
pub const ADD_PREFAB: &str = "+ Make prefab";

/// How opaque the things that come and go are this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Appear {
    pub page: f32,
    pub menu: f32,
    pub toast: f32,
}

impl Default for Appear {
    fn default() -> Self {
        Self {
            page: 1.0,
            menu: 1.0,
            toast: 1.0,
        }
    }
}

/// Clips what follows to `rect` until the matching `pop_layer`.
fn clip_to(scene: &mut Scene, rect: Rect) {
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            f64::from(rect.x),
            f64::from(rect.y),
            f64::from(rect.right()),
            f64::from(rect.bottom()),
        ),
    );
}

/// Draws `draw` at `alpha` over `rect`: whole when it is whole, nothing
/// when it is nothing, and in a layer in between.
fn faded(scene: &mut Scene, rect: Rect, alpha: f32, draw: impl FnOnce(&mut Scene)) {
    if alpha >= 1.0 {
        draw(scene);
        return;
    }
    if alpha <= 0.0 {
        return;
    }
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        alpha,
        Affine::IDENTITY,
        &KRect::new(
            f64::from(rect.x),
            f64::from(rect.y),
            f64::from(rect.right()),
            f64::from(rect.bottom()),
        ),
    );
    draw(scene);
    scene.pop_layer();
}

fn draw_rack(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &RackChrome<'_>) {
    let p = &theme.palette;
    let l = &chrome.layout;

    draw_rack_tabs(
        scene,
        theme,
        labels,
        &l.tabs,
        crate::document::RackTab::Instruments,
        match chrome.hover {
            Some(RackHit::Tab(tab)) => Some(tab),
            _ => None,
        },
    );

    let hovered = match chrome.hover {
        Some(RackHit::Row(index) | RackHit::Mute(index) | RackHit::Solo(index)) => Some(index),
        _ => None,
    };
    // Clipped to the list: while it glides, a row is half out of it.
    clip_to(scene, l.list);
    for row in &l.rows {
        let Some(channel) = chrome.channels.get(row.index) else {
            continue;
        };
        if row.index == chrome.selected {
            fill_rect(scene, row.frame, p.selection);
        } else if hovered == Some(row.index) {
            // Fainter than the selection: "you are pointing at this" and "this
            // is the one open in the roll" must not look the same.
            fill_rect(scene, row.frame, p.row_accidental);
        }
        // Feeding the strip selected in the mixer: ringed in its colour.
        if let Some((colour, rows)) = chrome.glow
            && rows.contains(&row.index)
        {
            stroke_rect_rounded(scene, row.frame.inset(1.0), 3.0, 2.0, Color(colour));
        }
        // A channel with no soundfont on it is drawn in the muted ink: a
        // channel that cannot make a sound and looks like one that can is the
        // most confusing thing a rack can do.
        let ink = if channel.has_instrument {
            p.text
        } else {
            p.text_muted
        };
        if let Some(text) = labels.get(&channel.name) {
            draw_text_clipped(
                scene,
                text,
                row.name,
                row.name.x + 6.0,
                row.name.y + (row.name.height - text.height) / 2.0,
                if channel.muted { p.text_muted } else { ink },
            );
            if chrome.renaming == Some(row.index) {
                draw_rename_marks(
                    scene,
                    theme,
                    row.name,
                    row.name.x + 7.0,
                    text.width,
                    chrome.rename,
                );
            }
        }
        for (rect, on, icon, colour, what) in [
            (
                row.solo,
                channel.soloed,
                crate::icon::Icon::Solo,
                p.accent,
                RackHit::Solo(row.index),
            ),
            (
                row.mute,
                channel.muted,
                crate::icon::Icon::Mute,
                p.meter_peak,
                RackHit::Mute(row.index),
            ),
        ] {
            draw_switch_icon(scene, p, rect, icon, on, colour, chrome.hover == Some(what));
        }

        // The button that opens this channel's instrument in a window of its
        // own (TDD §7.2, §7.5).
        //
        // **It was hit-tested and never drawn.** A rectangle you cannot see is
        // not a button, and this one is now the only way to open an instrument
        // at all — the tab it used to switch to is gone. Found the way the
        // other four of its kind were: by opening the window and looking at
        // the row. Drawn as the glyph and not a letter, because "E" beside "S"
        // and "M" reads as a third switch.
        if !row.edit.is_empty() {
            let lit = chrome.hover == Some(RackHit::Edit(row.index));
            fill_rect_rounded(scene, row.edit, 2.0, if lit { p.accent } else { p.border });
            let side = (row.edit.height * 0.62).min(row.edit.width * 0.62);
            draw_icon(
                scene,
                crate::icon::Icon::Sliders,
                Rect::new(
                    row.edit.x + (row.edit.width - side) / 2.0,
                    row.edit.y + (row.edit.height - side) / 2.0,
                    side,
                    side,
                ),
                if lit { p.panel } else { p.text_muted },
            );
        }

        // Where the channel goes, **as the track's colour** — Ty's choice
        // (`docs/ux-routing-and-learning-plan.md` §4): colour only, the name
        // in the tip. The master is its grey. Lit with a ring rather than a
        // fill when pointed at, so the colour it is saying stays said.
        let strip =
            crate::canvas::route_strip(channel.route, chrome.route_colors.len().checked_sub(1));
        let colour = strip
            .and_then(|strip| chrome.route_colors.get(strip))
            .map_or(p.border, |c| Color(*c));
        let lit = chrome.hover == Some(RackHit::Route(row.index))
            || chrome.route_menu_open == Some(row.index);
        fill_rect_rounded(scene, row.route, 2.0, colour);
        if lit {
            stroke_rect_rounded(scene, row.route.inset(-1.0), 3.0, 1.5, p.text);
        }
    }

    scene.pop_layer();

    // The add button, always at the bottom.
    fill_rect_rounded(scene, l.add, theme.metrics.corner_radius, p.accent);
    if let Some(text) = labels.get(ADD_CHANNEL) {
        draw_text_clipped(
            scene,
            text,
            l.add,
            l.add.x + ((l.add.width - text.width) / 2.0).max(0.0),
            l.add.y + (l.add.height - text.height) / 2.0,
            p.panel,
        );
    }

    draw_route_menu(scene, theme, labels, chrome);
}

/// The route chip's drop-down. **Last, over everything in the rack**, which is
/// what a menu is: it is not part of the layout it covers.
fn draw_route_menu(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &RackChrome<'_>) {
    let Some(menu) = chrome.route_menu else {
        return;
    };
    if menu.frame.is_empty() {
        return;
    }
    // Drawn over other content: solid grounds (`Palette::solid`).
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    fill_rect_rounded(scene, menu.frame, m.corner_radius, p.border);
    fill_rect_rounded(
        scene,
        menu.frame.inset(1.0),
        m.corner_radius,
        p.panel_header,
    );

    // Which row the channel is already on, so the menu says where you are as
    // well as where you could go.
    let current = chrome
        .route_menu_open
        .and_then(|index| chrome.channels.get(index))
        .map(|channel| match channel.route {
            Some(track) if track + 1 < chrome.strips => crate::canvas::RouteChoice::Track(track),
            _ => crate::canvas::RouteChoice::Master,
        });

    for (choice, rect) in &menu.items {
        if rect.is_empty() {
            continue;
        }
        let on = current == Some(*choice);
        if on {
            fill_rect_rounded(scene, *rect, m.corner_radius, p.accent);
        }
        let caption = menu.label(*choice, chrome.route_names);
        let Some(text) = labels.get(&caption) else {
            continue;
        };
        let text_x = draw_route_swatch(scene, theme, *rect, *choice, chrome.route_colors);
        draw_text_clipped(
            scene,
            text,
            *rect,
            text_x,
            rect.y + (rect.height - text.height) / 2.0,
            if on {
                p.panel
            } else if *choice == crate::canvas::RouteChoice::New {
                // The one row that is not a destination.
                p.text_muted
            } else {
                p.text
            },
        );
    }
}

/// A route menu row's swatch — the destination's colour, the master's grey —
/// at the row's left, and where the row's name starts after it. A row that
/// is not a destination (a new track, nowhere) keeps the same indent, so the
/// names line up.
///
/// The route chip is only a colour (`docs/ux-routing-and-learning-plan.md`
/// §4), so the menu that sets it is where a person learns which is which.
fn draw_route_swatch(
    scene: &mut Scene,
    theme: &Theme,
    row: Rect,
    choice: crate::canvas::RouteChoice,
    colours: &[[u8; 4]],
) -> f32 {
    use crate::canvas::RouteChoice;
    let pad = theme.metrics.panel_padding.min(row.width);
    let side = (row.height * 0.5).clamp(6.0, 12.0);
    let colour = match choice {
        RouteChoice::Track(strip) => colours.get(strip).copied(),
        RouteChoice::Master => colours.last().copied(),
        _ => None,
    };
    if let Some(colour) = colour {
        fill_rect_rounded(
            scene,
            Rect::new(row.x + pad, row.y + (row.height - side) / 2.0, side, side),
            2.0,
            Color(colour),
        );
    }
    row.x + pad + side + 6.0
}

/// The caption on the rack's add button, in one place so the window can shape
/// exactly the string the renderer will look for.
pub const ADD_CHANNEL: &str = "+ Add instrument";

/// The last row of the category chooser: makes one rather than choosing one.
///
/// A category is a folder (§P.3), so a person's categories are free-form and
/// "Save as…" is where a new one comes from — there is no other gesture in the
/// program that makes one, and there does not need to be.
pub const NEW_CATEGORY: &str = "New category\u{2026}";

/// The editor column's tab captions. Two, since the instrument, the effect
/// and the automation curve became windows of their own — see
/// [`draw_editor_window`].
pub const TAB_ROLL: &str = "Piano roll";
pub const TAB_MIXER: &str = "Mixer";

/// The caption on a strip's empty rack row. Short, because the row is the
/// width of a mixer strip and a longer word would be clipped to the same three
/// letters anyway.
pub const ADD_INSERT: &str = "+ fx";

/// What the empty column past the last strip says.
pub const ADD_TRACK: &str = "+";

/// The track-options column's own captions, in one place so the window shapes
/// exactly the strings the renderer looks for.
pub const EFFECTS_HEADING: &str = "Effects";
pub const ADD_EFFECT: &str = "+ Add effect";
pub const SENDS_HEADING: &str = "Sends";
pub const ADD_SEND: &str = "+ Add send";
/// Which side of the fader a send is taken from.
pub const SEND_PRE: &str = "pre";
pub const SEND_POST: &str = "post";
/// The handle a row is picked up by, and the cross that throws it away.
pub const GRIP: &str = "\u{2261}";
pub const REMOVE: &str = "\u{00d7}";

/// What the output row says, given where the track goes.
///
/// Built here rather than in the drawing code so the window can shape exactly
/// the string that will be looked for — `Labels` is keyed by the text itself.
pub fn output_label(name: &str) -> String {
    format!("Out \u{25b8} {name}")
}

/// What the growing block says while a take is being recorded, in one place so
/// the window can shape exactly the string the renderer will look for.
pub const RECORDING: &str = "Recording";

/// What the instrument tab says when the channel is playing nothing.
pub const NO_INSTRUMENT: &str =
    "this channel has no soundfont yet \u{2014} pick one from the browser";

/// What an instrument window says when there is nothing to show, by what the
/// channel is. Only a SoundFont player is waiting for a soundfont:
///
/// > *"it will be saying stuff for soundfonts while u have a sampler and its
/// > confusing."*
pub fn no_instrument_text(kind: Option<fontelle_types::InstrumentKind>) -> &'static str {
    use fontelle_types::InstrumentKind as K;
    match kind {
        Some(K::SoundFont) | None => NO_INSTRUMENT,
        Some(K::Sampler) => {
            "this sampler has no sound yet \u{2014} drag one onto it from the Import tab"
        }
        Some(K::Plugin) => "this channel has no plugin yet \u{2014} choose one from its menu",
        Some(K::Vocal) => {
            "a vocal track has no instrument panel \u{2014} write notes and lyrics in the piano roll"
        }
        Some(K::Flopsynth) | Some(K::Osc3) | Some(K::DrumMachine) => {
            "this instrument could not be read \u{2014} choose Change instrument to start again"
        }
    }
}

fn draw_editor_tabs(scene: &mut Scene, theme: &Theme, chrome: &Chrome<'_>) {
    let p = &theme.palette;
    let m = &theme.metrics;
    for (which, rect, caption, icon) in [
        (
            EditorTab::Roll,
            chrome.tabs.roll,
            TAB_ROLL,
            crate::icon::Icon::Piano,
        ),
        (
            EditorTab::Mixer,
            chrome.tabs.mixer,
            TAB_MIXER,
            crate::icon::Icon::Sliders,
        ),
    ] {
        if rect.is_empty() {
            continue;
        }
        let on = chrome.tab == which;
        let lit = chrome.hover_tab == Some(which);
        fill_rect_rounded(
            scene,
            rect,
            m.corner_radius,
            if on {
                p.accent
            } else if lit {
                p.border
            } else {
                p.panel
            },
        );
        let ink = if on { p.panel } else { p.text };
        // The glyph, then the caption beside it: a tab is found by its picture
        // and confirmed by its name, and a tab strip of pictures alone is one
        // you have to learn before you can use it.
        let side = rect.height * 0.62;
        let glyph = Rect::new(
            rect.x + 6.0,
            rect.y + (rect.height - side) / 2.0,
            side,
            side,
        );
        let text = labels_get(chrome.labels, caption);
        let width = text.map_or(0.0, |t| t.width);
        let content = side + 4.0 + width;
        let left = rect.x + ((rect.width - content) / 2.0).max(2.0);
        draw_icon(
            scene,
            icon,
            Rect::new(left, glyph.y, side, side).intersection(&rect),
            ink,
        );
        if let Some(text) = text {
            draw_text_clipped(
                scene,
                text,
                rect,
                left + side + 4.0,
                rect.y + (rect.height - text.height) / 2.0,
                ink,
            );
        }
    }
}

/// A glyph and its caption, centred together in `area`.
///
/// Both, not one: a button is found by its picture and confirmed by its name,
/// and a strip of pictures alone is one you have to learn before you can use
/// it. Draws the caption alone if it has not been shaped, and the glyph alone
/// if there is no room for words.
pub fn draw_captioned_icon(
    scene: &mut Scene,
    labels: &Labels,
    icon: crate::icon::Icon,
    caption: &str,
    area: Rect,
    color: Color,
) {
    if area.is_empty() {
        return;
    }
    let side = (area.height * 0.66).min(area.width);
    let text = labels_get(labels, caption);
    let width = text.map_or(0.0, |t| t.width);
    let gap = if width > 0.0 { 4.0 } else { 0.0 };
    let content = side + gap + width;
    let left = area.x + ((area.width - content) / 2.0).max(2.0);
    let y = area.y + (area.height - side) / 2.0;
    draw_icon(
        scene,
        icon,
        Rect::new(left, y, side, side).intersection(&area),
        color,
    );
    if let Some(text) = text
        && left + side + gap + width <= area.right() + 0.5
    {
        draw_text_clipped(
            scene,
            text,
            area,
            left + side + gap,
            area.y + (area.height - text.height) / 2.0,
            color,
        );
    }
}

/// How thick an icon's strokes are, as a fraction of the box it is drawn in.
///
/// One tenth: heavy enough to read at sixteen pixels, light enough that a
/// pencil still looks like a pencil at forty.
const ICON_STROKE: f32 = 0.10;

/// Draws `icon` inside `area`, in `color` (TDD §16.1).
///
/// The unit box maps onto the **largest square** that fits, centred — an icon
/// stretched to a wide button is a wrong shape, not a big one. See
/// [`crate::icon`] for why these are paths rather than files.
pub fn draw_icon(scene: &mut Scene, icon: crate::icon::Icon, area: Rect, color: Color) {
    use crate::icon::Shape;

    let side = area.width.min(area.height);
    if side <= 0.0 {
        return;
    }
    let x0 = area.x + (area.width - side) / 2.0;
    let y0 = area.y + (area.height - side) / 2.0;
    let at = |p: (f32, f32)| Point::new((x0 + p.0 * side) as f64, (y0 + p.1 * side) as f64);
    let stroke = Stroke::new((side * ICON_STROKE).max(0.75) as f64)
        .with_caps(vello::kurbo::Cap::Round)
        .with_join(vello::kurbo::Join::Round);
    let ink = color.to_peniko();

    for shape in crate::icon::shapes(icon) {
        match shape {
            Shape::Line { points, closed } => {
                let mut path = BezPath::new();
                for (index, p) in points.iter().enumerate() {
                    if index == 0 {
                        path.move_to(at(*p));
                    } else {
                        path.line_to(at(*p));
                    }
                }
                if closed {
                    path.close_path();
                }
                scene.stroke(&stroke, Affine::IDENTITY, ink, None, &path);
            }
            Shape::Poly(points) => {
                let mut path = BezPath::new();
                for (index, p) in points.iter().enumerate() {
                    if index == 0 {
                        path.move_to(at(*p));
                    } else {
                        path.line_to(at(*p));
                    }
                }
                path.close_path();
                scene.fill(Fill::NonZero, Affine::IDENTITY, ink, None, &path);
            }
            Shape::Circle { at: c, r, filled } => {
                let circle = vello::kurbo::Circle::new(at(c), (r * side) as f64);
                if filled {
                    scene.fill(Fill::NonZero, Affine::IDENTITY, ink, None, &circle);
                } else {
                    scene.stroke(&stroke, Affine::IDENTITY, ink, None, &circle);
                }
            }
        }
    }
}

/// A Master's monitor deck: the loudness graph, the six read-outs, the
/// status line and its button, and a card behind each stage's knobs (Ty,
/// 2026-11-13: *"some more interesting and immersive buttons and maybe some
/// indicators and monitors"*).
fn draw_master_deck(scene: &mut Scene, theme: &Theme, labels: &Labels, master: &MasterChrome) {
    use crate::canvas::{
        MASTER_AXIS_LUFS, master_axis_label, master_big, master_lufs_y, master_measure_caption,
        master_status, master_target_label, master_tiles,
    };
    let p = &theme.palette;
    let m = &theme.metrics;
    let deck = &master.deck;
    let view = &master.view;
    let radius = m.corner_radius + 2.0;

    // The cards first, under everything a card holds.
    for (_, card) in &deck.cards {
        fill_rect_vertical(
            scene,
            *card,
            radius,
            mix(p.panel, p.accent, 0.07),
            mix(p.panel, p.window, 0.35),
        );
        stroke_rect_rounded(scene, *card, radius, 1.0, mix(p.border, p.accent, 0.25));
    }

    // The graph: a lit glass panel, the scale, the target band, then the
    // momentary line faint and the short-term line bright over its fill.
    let g = deck.graph;
    fill_rect_vertical(
        scene,
        g,
        radius,
        mix(p.window, p.accent, 0.10),
        mix(p.window, Color([0, 0, 0, 255]), 0.25),
    );
    for lufs in MASTER_AXIS_LUFS {
        let y = master_lufs_y(g, lufs).round() + 0.5;
        fill_rect(
            scene,
            Rect::new(g.x + 1.0, y, g.width - 2.0, 1.0),
            p.grid_line.with_alpha(0x90),
        );
        if let Some(text) = labels.get_small(&master_axis_label(lufs)) {
            draw_text_clipped(
                scene,
                text,
                g,
                g.right() - text.width - 6.0,
                y - text.height - 1.0,
                p.text_muted.with_alpha(0xb0),
            );
        }
    }
    if let Some(target) = view.target_lufs {
        let y = master_lufs_y(g, target);
        let band = (master_lufs_y(g, target - 1.0) - y).abs();
        fill_rect(
            scene,
            Rect::new(g.x + 1.0, y - band, g.width - 2.0, band * 2.0),
            p.accent.with_alpha(0x1c),
        );
        fill_rect(
            scene,
            Rect::new(g.x + 1.0, y.round(), g.width - 2.0, 1.5),
            p.accent.with_alpha(0xc0),
        );
        if let Some(text) = labels.get_small(&master_target_label(target)) {
            draw_text_clipped(scene, text, g, g.x + 10.0, y + 3.0, p.accent);
        }
    }
    stroke_polyline(
        scene,
        &master.momentary,
        g,
        1.0,
        p.text_muted.with_alpha(0x70),
    );
    fill_under_polyline(scene, &master.trace, g, p.accent.with_alpha(0x2a));
    glow_polyline(scene, &master.trace, g, p.accent);
    if let Some(&(x, y)) = master.trace.last() {
        fill_glow(scene, (x - 1.0, y), 7.0, p.accent, 0xa0);
    }
    stroke_rect_rounded(scene, g, radius, 1.0, mix(p.border, p.accent, 0.35));
    // The big number, top left: what the needle says now.
    let big = master_big(view);
    if let Some(text) = labels.get_styled(&big, crate::canvas::MASTER_BIG_STYLE) {
        draw_text_clipped(scene, text, g, g.x + 14.0, g.y + 10.0, p.text);
        if let Some(unit) = labels.get_small("LUFS short-term") {
            draw_text_clipped(
                scene,
                unit,
                g,
                g.x + 16.0,
                g.y + 12.0 + text.height,
                p.text_muted,
            );
        }
    }

    // The six read-outs: a caption, a number, a meter.
    for (tile, rect) in master_tiles(view).iter().zip(deck.tiles) {
        fill_rect_vertical(scene, rect, radius, mix(p.window, p.accent, 0.05), p.window);
        stroke_rect_rounded(scene, rect, radius, 1.0, p.border);
        if let Some(text) = labels.get_small(tile.caption) {
            draw_text_clipped(scene, text, rect, rect.x + 10.0, rect.y + 6.0, p.text_muted);
        }
        if let Some(text) = labels.get(&tile.value) {
            draw_text_clipped(scene, text, rect, rect.x + 10.0, rect.y + 20.0, p.text);
        }
        let bar = Rect::new(rect.x + 10.0, rect.bottom() - 11.0, rect.width - 20.0, 5.0);
        fill_rect_rounded(scene, bar, 2.5, mix(p.window, p.border, 0.8));
        let warn = match tile.caption {
            "Ceiling" => tile.bar.fill > 0.5,
            "Peak" => tile
                .bar
                .mark
                .is_some_and(|mark| tile.bar.fill >= mark - 0.005),
            "Stereo" => tile.bar.fill < 0.5,
            _ => false,
        };
        let ink = if warn { p.meter_peak } else { p.accent };
        let filled = if tile.bar.from_middle {
            let middle = bar.x + bar.width / 2.0;
            let at = bar.x + bar.width * tile.bar.fill;
            fill_rect(
                scene,
                Rect::new(middle - 0.5, bar.y - 2.0, 1.0, bar.height + 4.0),
                p.text_muted,
            );
            Rect::new(middle.min(at), bar.y, (at - middle).abs(), bar.height)
        } else {
            Rect::new(bar.x, bar.y, bar.width * tile.bar.fill, bar.height)
        };
        fill_rect_rounded(scene, filled, 2.5, ink);
        if let Some(mark) = tile.bar.mark {
            let x = bar.x + bar.width * mark;
            fill_rect(
                scene,
                Rect::new(x - 1.0, bar.y - 3.0, 2.0, bar.height + 6.0),
                p.text,
            );
        }
    }

    // The status line: a lamp, the sentence, the button.
    let status = deck.status;
    fill_rect_rounded(scene, status, radius, mix(p.window, p.accent, 0.06));
    stroke_rect_rounded(scene, status, radius, 1.0, p.border);
    let lamp = if view.measuring || (view.measured && view.target_lufs.is_some()) {
        p.accent
    } else if view.target_lufs.is_none() {
        p.text_muted
    } else {
        p.meter
    };
    let lamp_at = (status.x + 16.0, status.y + status.height / 2.0);
    fill_glow(scene, lamp_at, 9.0, lamp, 0x90);
    fill_glow(scene, lamp_at, 4.0, lighten(lamp, 0.3), 0xff);
    let sentence_room = Rect::new(
        status.x + 30.0,
        status.y,
        (deck.measure.x - status.x - 38.0).max(0.0),
        status.height,
    );
    if let Some(text) = labels.get(&master_status(view)) {
        draw_text_clipped(
            scene,
            text,
            sentence_room,
            sentence_room.x,
            status.y + (status.height - text.height) / 2.0,
            p.text,
        );
    }
    let button = deck.measure;
    let fill = if view.measuring {
        mix(p.accent, p.window, 0.55)
    } else if master.hover_measure {
        lighten(p.accent, 0.18)
    } else {
        p.accent
    };
    if master.hover_measure && !view.measuring {
        fill_glow(
            scene,
            (
                button.x + button.width / 2.0,
                button.y + button.height / 2.0,
            ),
            button.width * 0.6,
            p.accent,
            0x40,
        );
    }
    fill_rect_vertical(
        scene,
        button,
        button.height / 2.0,
        lighten(fill, 0.12),
        fill,
    );
    if let Some(text) = labels.get(master_measure_caption(view)) {
        draw_text_clipped(
            scene,
            text,
            button,
            button.x + (button.width - text.width) / 2.0,
            button.y + (button.height - text.height) / 2.0,
            p.window,
        );
    }
}

fn labels_get<'a>(labels: &'a Labels, caption: &str) -> Option<&'a TextLayout> {
    labels.get(caption)
}

/// The instrument editor: a panel of knobs over one channel's patch.
///
/// Every control is the same shape — a caption, a dial or a chip, and the value
/// underneath in its own units. A knob whose number you cannot read is a knob
/// you cannot set, which is the whole difference between this and a row of
/// anonymous sliders in a host's generic editor.
fn draw_instrument(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &InstrumentChrome<'_>,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let l = &chrome.layout;
    if l.body.is_empty() {
        return;
    }

    // **The name, as a field.** *"the name section in the instrument window
    // for the soundfont player should be kind of like field instead of a bar
    // and i should be able to drag soundfonts into it."* A field is a thing
    // you can put something *in*, and that is what this one is for — it is the
    // drop target for a soundfont carried out of the browser, so it is drawn
    // sunken and outlined rather than as a filled strip.
    if !l.name.is_empty() {
        fill_rect_rounded(scene, l.name, m.corner_radius, p.window);
        stroke_rect_rounded(scene, l.name, m.corner_radius, 1.0, p.border);
        if let Some(text) = labels.get(&chrome.view.title) {
            draw_text_clipped(
                scene,
                text,
                l.name,
                l.name.x + 6.0,
                l.name.y + (l.name.height - text.height) / 2.0,
                p.text,
            );
        }
    }

    // A Master's monitor deck and the cards its knobs sit in
    // (`canvas::master_meter`).
    if let Some(master) = &chrome.meter {
        draw_master_deck(scene, theme, labels, master);
    }

    // The key row, above the first heading. A chip rather than a knob, because
    // a key names a track and a track is not a number with a range — and
    // because choosing one is a press rather than a turn.
    //
    // The **chosen** chip is filled rather than outlined. There is always one,
    // because "no key" is one of them.
    //
    // The preset row that used to sit above this one is gone: a preset is a
    // file now and the bar in the window's header is where every device's
    // are chosen (`docs/flopsynth-plan.md` §P.9).
    for (chips, names, chosen, hovered) in [(
        &l.keys,
        &chrome.view.keys,
        chrome.view.key,
        chrome.hover_key,
    )] {
        for (index, rect) in chips {
            let Some(name) = names.get(*index) else {
                continue;
            };
            if rect.is_empty() {
                continue;
            }
            let lit = hovered == Some(*index);
            let picked = chosen == Some(*index);
            fill_rect_rounded(
                scene,
                *rect,
                m.corner_radius,
                match (picked, lit) {
                    (true, _) => p.accent,
                    (false, true) => p.row_accidental,
                    (false, false) => p.panel_header,
                },
            );
            stroke_rect_rounded(scene, *rect, m.corner_radius, 1.0, p.border);
            if let Some(text) = labels.get(name.as_str()) {
                draw_text_clipped(
                    scene,
                    text,
                    *rect,
                    rect.x + 6.0,
                    rect.y + (rect.height - text.height) / 2.0,
                    // The palette has no on-accent colour; the accent is a
                    // fill light enough that the panel's own text reads on it,
                    // which is what every other selected row here uses.
                    p.text,
                );
            }
        }
    }

    for (index, rect) in &l.headings {
        let Some(group) = chrome.view.groups.get(*index) else {
            continue;
        };
        if rect.is_empty() {
            continue;
        }
        fill_rect(
            scene,
            Rect::new(rect.x, rect.bottom() - 1.0, rect.width, 1.0),
            p.border,
        );
        if let Some(text) = labels.get(&group.name) {
            draw_text_clipped(
                scene,
                text,
                *rect,
                rect.x + 2.0,
                rect.y + (rect.height - text.height) / 2.0,
                p.text_muted,
            );
        }
    }

    for (group, index, cell) in &l.cells {
        let Some(param) = chrome.view.param(*group, *index) else {
            continue;
        };
        if cell.is_empty() {
            continue;
        }
        let hot = chrome.active == Some((*group, *index));
        let lit = hot || chrome.hover == Some((*group, *index));
        draw_param_cell(scene, theme, labels, param, *cell, hot, lit);
    }
}

/// One control in its cell: the caption over it, the dial, switch, list or
/// button, and the read-out under it — the knob grid's and the singer
/// panel's alike, so a knob means the same thing on both.
pub(crate) fn draw_param_cell(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    param: &crate::canvas::InstrumentParam,
    cell: Rect,
    hot: bool,
    lit: bool,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let cell = &cell;
    if lit {
        fill_rect_rounded(scene, *cell, m.corner_radius, p.row_accidental);
    }

    // The caption over the control, the read-out under it.
    // Two lines of text and the rest to the control: a dial squeezed into
    // a third of the cell is a smudge, not a knob.
    let line = m.row_height.min(cell.height * 0.26);
    let caption = Rect::new(cell.x, cell.y, cell.width, line);
    let readout = Rect::new(cell.x, cell.bottom() - line, cell.width, line);
    let control = Rect::new(
        cell.x,
        caption.bottom(),
        cell.width,
        (readout.y - caption.bottom()).max(0.0),
    );

    for (rect, caption_text, ink) in [
        (caption, param.label.as_str(), p.text_muted),
        (
            readout,
            param.display.as_str(),
            if hot { p.accent } else { p.text },
        ),
    ] {
        if let Some(text) = labels.get(caption_text) {
            draw_text_clipped(
                scene,
                text,
                rect,
                rect.x + ((rect.width - text.width) / 2.0).max(1.0),
                rect.y + (rect.height - text.height) / 2.0,
                ink,
            );
        }
    }

    match &param.kind {
        ParamKind::Knob => draw_knob(scene, theme, control, param.value, hot, param.automated),
        ParamKind::Switch => {
            let on = param.value >= 0.5;
            let chip = control.inset((control.height * 0.25).min(control.width * 0.3));
            fill_rect_rounded(
                scene,
                chip,
                chip.height / 2.0,
                if on { p.accent } else { p.border },
            );
            // A switch has no groove to recolour, so the ring goes round
            // the chip. Same statement as a knob's, in the one shape a
            // two-position control has.
            if param.automated {
                stroke_rect_rounded(
                    scene,
                    chip.inset(-2.0),
                    (chip.height / 2.0) + 2.0,
                    AUTOMATION_RING_WIDTH,
                    p.param_automated,
                );
            }
        }
        // A button: its word in a chip.
        ParamKind::Action => {
            let chip = control.inset(1.0);
            fill_rect_rounded(scene, chip, 4.0, p.border);
            if let Some(text) = labels.get_small(&param.display) {
                draw_text_clipped(
                    scene,
                    text,
                    chip,
                    chip.x + ((chip.width - text.width) / 2.0).max(1.0),
                    chip.y + (chip.height - text.height) / 2.0,
                    p.text,
                );
            }
        }
        ParamKind::Choice(options) => {
            // A row of pips saying where in the list you are: a chip that
            // only shows the current option gives no sense of how many
            // there are or how far round you have gone.
            let chosen = choice_index(&param.kind, param.value);
            let count = options.len().max(1);
            let pip = (control.width / (count as f32 * 2.0)).clamp(2.0, 7.0);
            let span = pip * (2 * count - 1) as f32;
            let y = control.y + (control.height - pip) / 2.0;
            for n in 0..count {
                let x = control.x + (control.width - span) / 2.0 + n as f32 * pip * 2.0;
                fill_rect_rounded(
                    scene,
                    Rect::new(x, y, pip, pip),
                    pip / 2.0,
                    if n == chosen { p.accent } else { p.border },
                );
            }
            // Round the whole row of pips, for the reason the switch's
            // goes round its chip.
            if param.automated {
                let row = Rect::new(
                    control.x + (control.width - span) / 2.0 - 3.0,
                    y - 3.0,
                    span + 6.0,
                    pip + 6.0,
                );
                stroke_rect_rounded(
                    scene,
                    row,
                    (pip + 6.0) / 2.0,
                    AUTOMATION_RING_WIDTH,
                    p.param_automated,
                );
            }
        }
    }
}
/// One dial: a track, and an arc from the bottom-left round to where the value
/// is.
///
/// An arc rather than a filled pie, because a pie reads as a level meter and a
/// dial is a *setting*. Built as a polyline: `vello` would draw a real arc, and
/// twenty-four segments is indistinguishable at this size and one less thing to
/// get wrong.
///
/// The angle runs **clockwise from twelve o'clock**, which is the one thing to
/// be careful of: screen y grows downwards, so the obvious spelling of an arc
/// comes out mirrored and the knob turns anticlockwise. The first version did.
/// How thick the ring round an automated control is drawn.
///
/// Wide enough that its interior samples the colour exactly rather than a
/// blend with what is under it — which is what makes it a claim a test can
/// check as well as one an eye can see.
const AUTOMATION_RING_WIDTH: f32 = 2.0;

fn draw_knob(scene: &mut Scene, theme: &Theme, area: Rect, value: f32, hot: bool, automated: bool) {
    let p = &theme.palette;
    if area.is_empty() {
        return;
    }
    let radius = (area.width.min(area.height) / 2.0 - 1.0).max(2.0);
    let cx = area.x + area.width / 2.0;
    let cy = area.y + area.height / 2.0;
    // The scale round the knob, like the marks printed on a panel; under
    // everything, so the arc and the halo sit over it.
    bridge::draw_knob_ticks(scene, theme, (cx, cy), radius);
    let value = value.clamp(0.0, 1.0);

    // Seven o'clock round to five o'clock — the 270-degree sweep every hardware
    // knob has, so "straight up" is the middle of the range.
    let angle_of = |t: f32| (-0.75 + 1.5 * t) * std::f32::consts::PI;
    let point = |t: f32, r: f32| {
        let a = angle_of(t);
        ((cx + r * a.sin()) as f64, (cy - r * a.cos()) as f64)
    };
    let path_of = |to: f32| {
        let mut path = BezPath::new();
        const STEPS: usize = 24;
        for step in 0..=STEPS {
            let point = point(to * step as f32 / STEPS as f32, radius);
            if step == 0 {
                path.move_to(point);
            } else {
                path.line_to(point);
            }
        }
        path
    };

    // The body, so the dial reads as an object rather than as a stray stroke.
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        p.panel_header.to_peniko(),
        None,
        &vello::kurbo::Circle::new((cx as f64, cy as f64), (radius - 2.0).max(1.0) as f64),
    );

    // The groove. **This is the ring §12.2 asks for**: when a lane owns the
    // control it is drawn in the automation colour rather than the chrome's,
    // so a knob somebody's automation is holding is tellable from one nobody
    // has touched — at a glance, and without a second badge to find room for.
    //
    // The groove rather than the value arc, because the value arc is the part
    // you read the setting off and it has to keep saying what the setting is.
    let width = (radius * 0.28).clamp(2.0, 4.0);
    scene.stroke(
        &Stroke::new(width as f64),
        Affine::IDENTITY,
        if automated {
            p.param_automated
        } else {
            p.grid_line_strong
        }
        .to_peniko(),
        None,
        &path_of(1.0),
    );
    if value > 0.0 {
        scene.stroke(
            &Stroke::new(width as f64),
            Affine::IDENTITY,
            if hot { p.accent } else { p.note }.to_peniko(),
            None,
            &path_of(value),
        );
    }

    // The pointer, so the value is readable at a glance rather than by
    // measuring an arc.
    let mut needle = BezPath::new();
    needle.move_to(point(value, radius * 0.25));
    needle.line_to(point(value, (radius - width).max(radius * 0.5)));
    scene.stroke(
        &Stroke::new((width * 0.6).max(1.5) as f64),
        Affine::IDENTITY,
        if hot { p.accent } else { p.text }.to_peniko(),
        None,
        &needle,
    );
}

/// The arrangement panel's own heading.
pub const ARRANGEMENT: &str = "Arrangement";

/// What is written on a lane that has no clips and no name yet.
pub const EMPTY_LANE: &str = "\u{2014}";

/// The arrangement (TDD §16.4): clips as blocks on lanes.
///
/// Four layers back to front, the same as the roll's: the lane shading, the bar
/// lines, the clips, the playhead. **Only the visible window is built** —
/// `visible_lanes` and `timeline_visible_ticks` bound every loop here.
/// The arrangement's controls.
///
/// The same shape as the roll's toolbar so the two panels read alike, with one
/// difference that matters: a button whose action would do nothing right now —
/// Paste with an empty clipboard — is drawn muted rather than hidden. A
/// control that comes and goes is harder to learn than one that is plainly
/// unavailable.
fn draw_timeline_toolbar(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &TimelineChrome<'_>,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    if chrome.layout.toolbar.is_empty() {
        return;
    }
    let timeline_snap = crate::canvas::snap_caption(chrome.view.snap);
    fill_rect(scene, chrome.layout.toolbar, p.panel_header);

    let selected = !chrome.selection.is_empty();
    for (control, rect) in &chrome.toolbar.items {
        if rect.is_empty() {
            continue;
        }
        // What this button would do, if pressed now.
        let live = match control {
            TimelineControl::Snap
            | TimelineControl::Stretch
            | TimelineControl::ZoomOut
            | TimelineControl::ZoomIn
            | TimelineControl::Draw
            | TimelineControl::Paint
            | TimelineControl::Select
            | TimelineControl::Slice => true,
            TimelineControl::Paste => chrome.can_paste,
            _ => selected,
        };
        // The tool that is on is lit, the way the roll's are: a pair of chips
        // where neither says which one you are in is a pair you have to press
        // to find out.
        let on = match control {
            TimelineControl::Draw => chrome.tool == crate::canvas::TimelineTool::Draw,
            TimelineControl::Paint => chrome.tool == crate::canvas::TimelineTool::Paint,
            TimelineControl::Select => chrome.tool == crate::canvas::TimelineTool::Select,
            TimelineControl::Slice => chrome.tool == crate::canvas::TimelineTool::Slice,
            TimelineControl::Stretch => chrome.stretch,
            _ => false,
        };
        // The snap chip is a read-out and always carries its frame: a bare
        // word in a toolbar is not something anyone reads as a control. That
        // is exactly how the roll's snap chip came to be reported missing.
        // The stretch switch is a word too, and an unlit word beside the snap
        // chip would read as a caption for it rather than as a switch of its own.
        if on
            || matches!(control, TimelineControl::Snap | TimelineControl::Stretch)
            || chrome.hover == Some(*control)
        {
            fill_rect_rounded(
                scene,
                *rect,
                m.corner_radius,
                if on {
                    p.accent
                } else if chrome.hover == Some(*control) {
                    p.border
                } else {
                    p.panel
                },
            );
        }
        let ink = if on {
            p.panel
        } else if live {
            p.text
        } else {
            p.text_muted
        };
        // A verb draws its glyph, a read-out its value — and a button whose
        // action would do nothing right now is drawn muted rather than
        // hidden, which is why `live` reaches the icon too.
        if let Some(icon) = control.icon() {
            draw_icon(scene, icon, rect.inset(rect.height * 0.24), ink);
            continue;
        }
        let caption = match control {
            TimelineControl::Snap => &timeline_snap,
            TimelineControl::Stretch => crate::canvas::stretch_caption(chrome.stretch_mode),
            other => other.label(),
        };
        let Some(text) = labels.get(caption) else {
            continue;
        };
        draw_text_clipped(
            scene,
            text,
            *rect,
            rect.x + ((rect.width - text.width) / 2.0).max(1.0),
            rect.y + (rect.height - text.height) / 2.0,
            ink,
        );
    }
}

fn draw_timeline(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &TimelineChrome<'_>,
    backdrop: Option<Section<'_>>,
) {
    let p = &theme.palette;
    let l = &chrome.layout;
    let v = &chrome.view;
    if l.grid.is_empty() {
        return;
    }
    fill_rect(scene, l.grid, p.panel);
    fill_rect(scene, l.headers, p.panel_header);

    let lanes = visible_lanes(v, l.grid, chrome.lanes.len());
    let ticks = timeline_visible_ticks(v, l.grid);

    // Alternating lane shading, so a block's row can be read off across a wide
    // arrangement without counting.
    for lane in lanes.clone() {
        let y = lane_to_y(v, l.grid, lane);
        let row = Rect::new(l.grid.x, y, l.grid.width, v.lane_height);
        if lane % 2 == 1 {
            fill_rect(scene, row.intersection(&l.grid), p.row_accidental);
        }
        fill_rect(
            scene,
            Rect::new(l.grid.x, y + v.lane_height - 1.0, l.grid.width, 1.0).intersection(&l.grid),
            p.grid_line,
        );

        // The lane's name, and a mute switch that is the whole row's left edge.
        let header =
            Rect::new(l.headers.x, y, l.headers.width, v.lane_height).intersection(&l.headers);
        if header.is_empty() {
            continue;
        }
        let info = chrome.lanes.get(lane);
        let muted = info.is_some_and(|i| i.muted);
        let soloed = info.is_some_and(|i| i.soloed);
        // Selected — a click on the header — lit like a selected rack row:
        // where new material with no row of its own will land.
        if chrome.selected_lane == Some(lane) || chrome.also_selected.contains(&lane) {
            fill_rect(scene, header, p.selection);
        }
        fill_rect(
            scene,
            Rect::new(header.x, header.y, 3.0, header.height),
            if muted { p.meter_peak } else { p.accent },
        );
        // Its mute and solo, at the right end, drawn as the rack draws its
        // pair. Before the name, so a long name is clipped short of them.
        let (mute_switch, solo_switch) = crate::canvas::lane_switches(header);
        // **Icons, not letters in boxes** — Ty: *"turn the mute and solo
        // buttons on the tracks into actual icons and not letters inside of
        // buttons"*. The speaker and the headphones, muted ink when off and
        // their own colour when on, with nothing drawn behind them.
        for (rect, on, icon, colour) in [
            (mute_switch, muted, crate::icon::Icon::Mute, p.meter_peak),
            (solo_switch, soloed, crate::icon::Icon::Solo, p.accent),
        ] {
            if rect.is_empty() {
                continue;
            }
            // On, a soft wash of its colour behind it: teal on grey alone was
            // too quiet a difference to read at a glance.
            if on {
                fill_rect_rounded(scene, rect.inset(-1.0), 3.0, colour.with_alpha(0x40));
            }
            draw_icon(
                scene,
                icon,
                rect.inset(1.0),
                if on { colour } else { p.text_muted },
            );
        }
        // Lane-style: the lane's track, as its colour — the chip a rack row
        // wears in rack-style, on the lane that owns the track here.
        let chip = info
            .and_then(|i| i.track_color)
            .map(|colour| (crate::canvas::lane_track_chip(header), colour))
            .filter(|(chip, _)| !chip.is_empty());
        if let Some((chip, colour)) = chip {
            fill_rect_rounded(scene, chip, 2.0, Color(colour));
        }
        let name_end = chip.map_or(mute_switch.x, |(chip, _)| chip.x);
        let name_area = if mute_switch.is_empty() {
            header
        } else {
            Rect::new(
                header.x,
                header.y,
                (name_end - 4.0 - header.x).max(0.0),
                header.height,
            )
        };
        let name = info.map_or(EMPTY_LANE, |i| i.name.as_str());
        if let Some(text) = labels.get(name) {
            draw_text_clipped(
                scene,
                text,
                name_area,
                header.x + 8.0,
                header.y + (header.height - text.height) / 2.0,
                if muted { p.text_muted } else { p.text },
            );
            if chrome.renaming == Some(lane) {
                draw_rename_marks(
                    scene,
                    theme,
                    header,
                    header.x + 9.0,
                    text.width,
                    chrome.rename,
                );
            }
        }
        fill_rect(
            scene,
            Rect::new(header.x, header.bottom() - 1.0, header.width, 1.0),
            p.border,
        );
    }

    // The theme's picture, over the lane shading and under the grid.
    draw_backdrop(scene, l.grid, backdrop);

    // The grid, faintest level first so the stronger wins where two land on
    // the same tick: bars and every fourth bar always, beats and finer once
    // there is room, single ticks at the deepest zooms.
    let _ = ticks;
    for (tick, level) in crate::canvas::timeline_grid_lines(v, l.grid, chrome.meter) {
        let colour = match level {
            crate::canvas::TimelineLine::Phrase => p.grid_line_strong,
            crate::canvas::TimelineLine::Bar => p.grid_line,
            _ => p.grid_line_sub,
        };
        let x = timeline_tick_to_x(v, l.grid, tick).floor();
        fill_rect(
            scene,
            Rect::new(x, l.grid.y, 1.0, l.grid.height).intersection(&l.grid),
            colour,
        );
    }

    // The time selection, as a band down the grid: what will loop, where it
    // is edited. Under the clips, so it tints rather than covers them.
    if let Some((from, to)) = chrome.loop_range {
        let x0 = timeline_tick_to_x(v, l.grid, from);
        let x1 = timeline_tick_to_x(v, l.grid, to);
        let band = Rect::new(x0, l.grid.y, (x1 - x0).max(0.0), l.grid.height).intersection(&l.grid);
        if !band.is_empty() {
            fill_rect(scene, band, p.selection);
        }
    }

    // The ghost of a first clip, on an arrangement with none — under where
    // the clip it promises will be. See `canvas::ghost_clip`.
    if let Some(strength) = chrome.ghost
        && let Some(ghost) =
            crate::canvas::ghost_clip(v, l.grid, chrome.clips, chrome.lanes.len(), chrome.meter)
    {
        draw_ghost_clip(
            scene,
            theme,
            labels,
            l.grid,
            ghost,
            crate::canvas::ghost_clip_hint(chrome.tool),
            strength,
        );
    }

    // The clips.
    for clip in chrome.clips {
        if !lanes.contains(&clip.lane) {
            continue;
        }
        if clip.start + clip.length < ticks.start || clip.start > ticks.end {
            continue;
        }
        let whole = clip_rect(v, l.grid, clip);
        let block = whole.intersection(&l.grid);
        if block.is_empty() {
            continue;
        }
        let selected = chrome.selection.contains(&clip.id);
        let automation = clip.kind == crate::document::ClipKind::Automation;
        // While a strip is chosen in the mixer, the blocks that do not feed
        // it step back. A block is its track's colour already
        // (`Session::clip_color`), so the old ring in that colour round the
        // ones that do was the block drawn twice — *"not some arbitrary
        // color and an outline"* (Ty, 2026-10-27).
        let aside = chrome.glow.is_some_and(|(_, ids)| !ids.contains(&clip.id));
        let body = if clip.muted {
            p.grid_line
        } else if selected {
            p.note_selected
        } else if aside {
            mix(Color(clip.color), p.panel, 0.65)
        } else {
            Color(clip.color)
        };
        // An automation block is a **ground for a curve**, so it is filled
        // dark rather than in the lane's colour: the shape is the content, and
        // a bright block with a line on it hides the line. A note block is the
        // other way round — the block *is* what there is to see.
        //
        // **Whatever else is true of it**, selection included. Reported from
        // using the window: *"when an automation clip is selected i cannot see
        // the graph at all so i have to unselect it to see how it actually
        // looks."* Selecting used to fill the block in the selection colour and
        // then stroke the curve in that same colour — a line painted onto its
        // own background, so the one moment you most need the shape was the one
        // moment it was gone. A selected block says so with an **edge** and
        // with the colour of its curve instead; see below.
        fill_rect_rounded(
            scene,
            block.inset(1.0),
            3.0,
            if automation { p.panel_header } else { body },
        );
        if automation {
            if selected {
                // The edge is what selection means here. Drawn before the
                // curve so the curve stays the brightest thing in the block.
                scene.stroke(
                    &Stroke::new(1.5),
                    Affine::IDENTITY,
                    p.note_selected.to_peniko(),
                    None,
                    &rounded(block.inset(1.0), 3.0),
                );
            }
            // Against the **whole** block, not the part on screen: the
            // anatomy the pointer is tested against is the whole block's,
            // and a curve measured against the visible part would slide as
            // the arrangement scrolled. Clipped to the grid instead.
            let lit: &[fontelle_types::PointId] = if chrome.point_clip == Some(clip.id) {
                chrome.point_selection
            } else {
                &[]
            };
            draw_automation_curve(scene, theme, l.grid, whole, clip, body, lit);
        } else if clip.kind == crate::document::ClipKind::Audio {
            // *"i should be able to see the waveform of the audio inside the
            // clip."* Same band as the note preview, same reason.
            draw_clip_waveform(scene, theme, l.grid, whole, clip, selected);
            if let Some(fraction) = clip.audio.fetching {
                draw_clip_fetching(scene, theme, labels, l.grid, whole, clip, fraction);
            }
            // And its fades over the waveform: the curve the player uses,
            // the part it takes away shaded, and — on the chosen block —
            // the handles that set it (TDD §15.2). See `canvas::fade_anatomy`.
            let hovered = chrome
                .hover_clip
                .filter(|(id, _)| *id == clip.id)
                .map(|(_, part)| part);
            let fading = chrome
                .fading
                .filter(|(id, _)| *id == clip.id)
                .map(|(_, end)| end);
            draw_clip_fades(
                scene, theme, labels, l.grid, whole, clip, selected, hovered, fading,
            );
        } else {
            // And a note clip shows the notes that are in it, for the same
            // reason: what is *in* a clip is the thing you are looking for
            // when you scan an arrangement.
            draw_clip_notes(scene, theme, l.grid, whole, clip, selected);
            // A vocal clip's phrases not sung yet: silence until they land.
            if let Some((_, spans)) = chrome.vocal_spans.iter().find(|(id, _)| *id == clip.id) {
                vocal::draw_clip_rendering(scene, theme, l.grid, whole, clip.length, spans);
            }
            // And the ones landing in it right now, while a take is being
            // recorded: the open clip is where the take goes, so the block
            // fills with the notes as they are played, in the record colour.
            if clip.open && !chrome.take_notes.is_empty() {
                draw_take_notes(scene, theme, l.grid, whole, clip, chrome.take_notes);
            }
        }
        // The open clip gets a bright edge: the roll below is showing this one,
        // and nothing else on screen said so.
        if clip.open {
            scene.stroke(
                &Stroke::new(2.0),
                Affine::IDENTITY,
                p.accent.to_peniko(),
                None,
                &rounded(block.inset(1.0), 3.0),
            );
        }
        // The seams between a looped clip's repeats. **Between** them, not
        // around them: a line at each end is a border, and a bordered block is
        // exactly the copy-and-paste picture looping is meant to stop looking
        // like. Drawn before the caption so the caption sits on top.
        let seams = crate::canvas::loop_marks(v, l.grid, clip);
        for x in &seams {
            let seam = Rect::new(*x, block.y + 1.0, 1.0, (block.height - 2.0).max(0.0))
                .intersection(&l.grid);
            if seam.is_empty() {
                continue;
            }
            fill_rect(scene, seam, p.panel);
            // A small notch out of the top edge at each seam, which is what
            // makes the repeats readable at a glance rather than only on
            // close inspection — the block reads as a strip of tiles.
            let notch = Rect::new(*x - 2.0, block.y + 1.0, 5.0, 3.0).intersection(&l.grid);
            if !notch.is_empty() {
                fill_rect(scene, notch, p.panel);
            }
        }
        // **The name, in the middle**, between the grips and the fade handles
        // rather than at the left where the front grip and the fade-in live:
        // Ty, *"there should be a name on each clip that is in the center of
        // the clip so its not overlapping any of the end of clip controls"*.
        // Across the top, a title — *"make them anchored closer to the top"*
        // — on a plate of the block's own colour, so it reads over the notes
        // or the wave under it. Cut to fit with an ellipsis, and left off a
        // block too narrow for a word. Clicking it opens the clip's menu.
        let caption = chrome
            .captions
            .get(&clip.id)
            .map_or(clip.name.as_str(), String::as_str);
        let slot = crate::canvas::clip_name_slot(whole, l.grid, clip);
        if let Some(text) = labels.get(caption)
            && let Some(name) = crate::canvas::clip_name_rect(slot, text.width)
        {
            let ink = if clip.muted || automation {
                // Behind the curve, not competing with it: on an automation
                // block the name says *which parameter*, and the shape is
                // what is actually being read.
                p.text_muted
            } else {
                p.panel
            };
            let plate =
                Rect::new(name.x - 4.0, name.y, name.width + 8.0, name.height).intersection(&block);
            if !plate.is_empty() && !automation {
                fill_rect_rounded(scene, plate, 3.0, body.with_alpha(0xe0));
            }
            let y = name.y + (name.height - text.height) / 2.0;
            draw_text_clipped(scene, text, block, name.x, y, ink);
        }
    }

    // Every block's edge, over everything: *"make it so that the edges of
    // clips are always visible and dont blend into eachother when they get
    // close or even overlapped."* Drawn after all the bodies rather than
    // with each, because a block painted later covers the end of the one
    // before it, and an edge painted with its body is under the next body.
    // One dark line, the ground's own colour, so two blocks of one colour
    // side by side are two blocks.
    for clip in chrome.clips {
        if !lanes.contains(&clip.lane) {
            continue;
        }
        let block = clip_rect(v, l.grid, clip).intersection(&l.grid);
        if block.is_empty() {
            continue;
        }
        scene.stroke(
            &Stroke::new(1.0),
            Affine::IDENTITY,
            p.window.to_peniko(),
            None,
            &rounded(block.inset(1.0), 3.0),
        );
    }
    // And where two blocks on a row lie over each other, stripes across the
    // part they share — see `canvas::clip_overlaps`. Diagonal, so they read
    // as a marking rather than as content: nothing else on the arrangement
    // runs at an angle. Over the stripes, when the two are audio, the
    // crossfade they are actually playing: two curves crossing.
    for shared in crate::canvas::clip_overlaps(v, l.grid, chrome.clips) {
        draw_clip_overlap(scene, theme, &shared);
    }

    if let Some(box_) = chrome.marquee {
        let box_ = box_.intersection(&l.grid);
        if !box_.is_empty() {
            fill_rect(scene, box_, p.selection);
            scene.stroke(
                &Stroke::new(1.0),
                Affine::IDENTITY,
                p.accent.to_peniko(),
                None,
                &KRect::new(
                    box_.x as f64,
                    box_.y as f64,
                    box_.right() as f64,
                    box_.bottom() as f64,
                ),
            );
        }
    }

    // The edge a snap-off drag has come to rest on: a line down the whole
    // grid, so the two edges that now meet are seen to meet.
    if let Some(tick) = chrome.magnet {
        // On the column the grid's own lines use, so it covers the line it
        // lands on rather than blurring beside it.
        let x = timeline_tick_to_x(v, l.grid, tick).floor();
        fill_rect(
            scene,
            Rect::new(x, l.grid.y, 1.0, l.grid.height).intersection(&l.grid),
            p.accent,
        );
    }

    // The cut tool. **Two marks, and they say two different things.**
    //
    // The stroke is the gesture — where the hand went — and it is drawn faint,
    // because it is feedback that the drag is happening and nothing more. The
    // bright marks are the *cuts*: one per clip the stroke crosses, at the
    // tick `clip_cuts` will actually divide it on, which is the pointer
    // snapped to the arrangement's grid.
    //
    // > *"instead of actually displaying it rounded to the grid that it's
    // > going to cut the actual clip at."*
    //
    // Drawing only the stroke was showing the question rather than the answer:
    // a line aimed a third of a beat late looked like a cut a third of a beat
    // late, and landed on the beat. See `canvas::slice_marks`, which asks the
    // same function the release will ask.
    if let Some((from, to)) = chrome.slice {
        let mut line = BezPath::new();
        line.move_to(Point::new(from.0 as f64, from.1 as f64));
        line.line_to(Point::new(to.0 as f64, to.1 as f64));
        scene.push_layer(
            Fill::NonZero,
            BlendMode::default(),
            1.0,
            Affine::IDENTITY,
            &KRect::new(
                l.grid.x as f64,
                l.grid.y as f64,
                l.grid.right() as f64,
                l.grid.bottom() as f64,
            ),
        );
        scene.stroke(
            &Stroke::new(1.0),
            Affine::IDENTITY,
            p.meter_peak.with_alpha(0x55).to_peniko(),
            None,
            &line,
        );
        for mark in crate::canvas::slice_marks(
            v,
            l.grid,
            chrome.clips,
            from,
            to,
            v.snap,
            &crate::canvas::MeterView::song(chrome.meter.clone()),
        ) {
            fill_rect(scene, mark, p.meter_peak);
            // A cap at each end, so a mark on a clip whose colour is close to
            // the ink still reads as a cut rather than as a stripe.
            for y in [mark.y, mark.bottom() - 3.0] {
                fill_rect(
                    scene,
                    Rect::new(mark.x - 2.0, y, mark.width + 4.0, 3.0),
                    p.meter_peak,
                );
            }
        }
        scene.pop_layer();
    }

    draw_timeline_ruler(scene, theme, labels, chrome);
    draw_timeline_toolbar(scene, theme, labels, chrome);

    // A border down the seam between the headers and the grid.
    fill_rect(
        scene,
        Rect::new(l.grid.x - 1.0, l.grid.y, 1.0, l.grid.height),
        p.border,
    );
    draw_focus_edge(scene, theme, chrome.panel.frame, chrome.focused);
}

/// How wide the focused pane's spine is.
const FOCUS_EDGE_PX: f32 = 2.0;

/// **Which canvas the keyboard is talking to**, said quietly.
///
/// > *"we need to make it possible to tell which window is currently focused
/// > that way you don't accidentally do something in the wrong window ... this
/// > needs to be subtle but easy to tell at a glance."*
///
/// A two-point bar down the inside of the focused pane's left edge, in the
/// accent. Chosen over the two louder readings for a reason each: **dimming
/// the unfocused pane's contents** would change the colour of the clips and
/// notes you are judging edits by, and a picture that shifts with focus is a
/// picture you cannot trust; **tinting a header** is quieter still but sits
/// outside the working area, where the eye is not.
///
/// A spine rather than the full outline this used to draw: an outline reads as
/// a selected object, and a pane is not an object you selected — it is where
/// you are. It is on the left because that is where both panes begin, so the
/// mark is always in the same place relative to what it marks.
fn draw_focus_edge(scene: &mut Scene, theme: &Theme, frame: Rect, focused: bool) {
    if !focused || frame.is_empty() {
        return;
    }
    let radius = theme.metrics.corner_radius.min(frame.height / 2.0);
    fill_rect_rounded(
        scene,
        Rect::new(
            frame.x,
            frame.y + radius,
            FOCUS_EDGE_PX,
            (frame.height - radius * 2.0).max(1.0),
        ),
        FOCUS_EDGE_PX / 2.0,
        theme.palette.accent,
    );
}

/// The notes inside a note clip's block (TDD §16.4).
///
/// *"make it so the midi clips in the arrangement arent just blank rectangles
/// but instead actually show a preview of the notes drawn out inside of it
/// like how other daws do."* The geometry is `canvas::clip_notes` — including
/// which passes of a loop are on screen — so this only has to choose an ink
/// and put the rectangles down.
///
/// The ink is the **block's own colour lightened**, not the palette's note
/// colour: a preview has to read as part of the clip it is in rather than as
/// something lying on top of it, and every lane has a different colour to be
/// part of.
/// The ghost of a first clip: a faint block with a dashed edge, in the
/// accent, and its tip inside it — or after it, where the block is too short
/// for the words. `strength` is the breath, 0..1. Clipped to the grid, so a
/// scrolled arrangement does not draw it over the lane names.
fn draw_ghost_clip(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    grid: Rect,
    ghost: Rect,
    hint: &str,
    strength: f32,
) {
    let p = &theme.palette;
    let strength = strength.clamp(0.0, 1.0);
    let alpha = |most: f32| (most * strength).round().clamp(0.0, 255.0) as u8;
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            grid.x as f64,
            grid.y as f64,
            grid.right() as f64,
            grid.bottom() as f64,
        ),
    );
    fill_rect_rounded(scene, ghost, 3.0, p.accent.with_alpha(alpha(70.0)));
    scene.stroke(
        &Stroke::new(1.5).with_dashes(0.0, [6.0, 4.0]),
        Affine::IDENTITY,
        p.accent.with_alpha(alpha(255.0)).to_peniko(),
        None,
        &rounded(ghost, 3.0),
    );
    if let Some(text) = labels.get(hint) {
        let inside = text.width + 16.0 <= ghost.width;
        let x = if inside {
            ghost.x + (ghost.width - text.width) / 2.0
        } else {
            ghost.right() + 8.0
        };
        let y = ghost.y + (ghost.height - text.height) / 2.0;
        let ink = p.text;
        let shown = Rect::new(x, ghost.y, text.width, ghost.height).intersection(&grid);
        draw_text_clipped(
            scene,
            text,
            shown,
            x,
            y,
            Color([ink.0[0], ink.0[1], ink.0[2], alpha(255.0).max(0x60)]),
        );
    }
    scene.pop_layer();
}

fn draw_clip_notes(
    scene: &mut Scene,
    theme: &Theme,
    grid: Rect,
    block: Rect,
    clip: &ClipInfo,
    selected: bool,
) {
    let rects = crate::canvas::clip_notes(block, grid, clip);
    if rects.is_empty() {
        return;
    }
    let p = &theme.palette;
    // On a selected block the body is already the selection colour, so the
    // notes take the panel's dark ink to stay legible against it.
    let ink = if selected || clip.muted {
        p.panel
    } else {
        lighten(Color(clip.color), 0.55)
    };

    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            grid.x as f64,
            grid.y as f64,
            grid.right() as f64,
            grid.bottom() as f64,
        ),
    );
    for rect in rects {
        // Rounded only when there is room to see a corner; below that the
        // rounding eats the note.
        if rect.height >= 3.0 && rect.width >= 3.0 {
            fill_rect_rounded(scene, rect, 1.0, ink);
        } else {
            fill_rect(scene, rect, ink);
        }
    }
    scene.pop_layer();
}

/// The notes of a take being recorded into `clip`, drawn into its block.
///
/// The same geometry as [`draw_clip_notes`] — `canvas::clip_notes` over the
/// take's notes as if they were the clip's, so a note lands exactly where it
/// will be drawn once it is kept — in the record colour, which is the one ink
/// on this panel that says "not in the document yet".
fn draw_take_notes(
    scene: &mut Scene,
    theme: &Theme,
    grid: Rect,
    block: Rect,
    clip: &ClipInfo,
    takes: &[crate::document::NotePreview],
) {
    let mut as_if = clip.clone();
    as_if.notes = takes.to_vec();
    let rects = crate::canvas::clip_notes(block, grid, &as_if);
    if rects.is_empty() {
        return;
    }
    let p = &theme.palette;
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            grid.x as f64,
            grid.y as f64,
            grid.right() as f64,
            grid.bottom() as f64,
        ),
    );
    for rect in rects {
        // A key that has only just gone down is a sliver, never nothing.
        let rect = Rect::new(rect.x, rect.y, rect.width.max(2.0), rect.height);
        if rect.height >= 3.0 && rect.width >= 3.0 {
            fill_rect_rounded(scene, rect, 1.0, p.meter_peak);
        } else {
            fill_rect(scene, rect, p.meter_peak);
        }
    }
    scene.pop_layer();
}

/// A colour moved `amount` of the way towards white.
///
/// For the note preview: a clip's own colour at full strength is the block it
/// is drawn on, so the notes have to be a step away from it, and a step
/// towards white keeps the hue the lane is identified by.
fn lighten(colour: Color, amount: f32) -> Color {
    let mix = |c: u8| (f32::from(c) + (255.0 - f32::from(c)) * amount) as u8;
    Color([
        mix(colour.0[0]),
        mix(colour.0[1]),
        mix(colour.0[2]),
        colour.0[3],
    ])
}

/// How far towards white a waveform is drawn against its block.
///
/// A step further than the note preview's, because a waveform is a thin line
/// where a note is a slab: the same distance from the ground reads fainter.
const WAVEFORM_LIGHTEN: f32 = 0.7;

/// How solid the waveform's **outline** is, against the core drawn solid
/// inside it — see `canvas::clip_waveform_core`. Enough that the extremes
/// are read as the take's reach, not so much that the core is lost in them.
const WAVEFORM_OUTLINE_ALPHA: u8 = 0x78;

/// The waveform inside an audio clip's block (TDD §15.3).
///
/// *"i should be able to see the waveform of the audio inside the clip."* The
/// geometry is `canvas::clip_waveform` — including which columns are on screen
/// — so this only has to choose an ink and put the rectangles down.
///
/// The ink is the block's own colour **lightened**, exactly as the note
/// preview's is and for the same reason: what is inside a clip has to read as
/// part of it rather than as something lying on top.
///
/// **Two tones.** The extremes are the outline, in a translucent ink; the
/// loudness (`canvas::clip_waveform_core`) is drawn solid inside it. The
/// outline says how far the take swung and the core how loud it was, and
/// for a voice the two are far apart — drawn as one shape, speech was a
/// fuzz of peaks; drawn as two, it reads as syllables. A preview without a
/// core yet draws the outline solid, so nothing is fainter for being older.
/// A clip whose file is still on its way from somebody sharing the song
/// (`docs/collab-plan.md` §7.3): its body hatched, and how far along it is
/// written across it. Silent until it lands — and saying so, which a plain
/// empty block would not.
fn draw_clip_fetching(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    grid: Rect,
    block: Rect,
    clip: &ClipInfo,
    fraction: f32,
) {
    let (_, body) = crate::canvas::clip_bands(block);
    let visible = body.intersection(&grid);
    if visible.is_empty() {
        return;
    }
    let p = &theme.palette;
    let ink = lighten(Color(clip.color), WAVEFORM_LIGHTEN).with_alpha(140);
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            visible.x as f64,
            visible.y as f64,
            visible.right() as f64,
            visible.bottom() as f64,
        ),
    );
    // Diagonals every few pixels, measured from the block so they do not
    // crawl as the arrangement scrolls.
    const PITCH: f32 = 7.0;
    let height = body.height;
    let mut x = body.x - height;
    while x < body.right() {
        scene.stroke(
            &Stroke::new(1.5),
            Affine::IDENTITY,
            ink.to_peniko(),
            None,
            &vello::kurbo::Line::new(
                (x as f64, body.bottom() as f64),
                ((x + height) as f64, body.y as f64),
            ),
        );
        x += PITCH;
    }
    scene.pop_layer();
    let caption = crate::canvas::fetching_caption(fraction);
    if let Some(text) = labels_get(labels, &caption) {
        let x = body.x + (body.width - text.width).max(0.0) / 2.0;
        let y = body.y + (body.height - text.height).max(0.0) / 2.0;
        // On a chip of the panel's colour: words straight over stripes are
        // stripes too.
        let chip = Rect::new(x - 5.0, y - 1.0, text.width + 10.0, text.height + 2.0)
            .intersection(&visible);
        if !chip.is_empty() {
            fill_rect_rounded(scene, chip, 3.0, p.panel.with_alpha(210));
        }
        draw_text_clipped(scene, text, visible, x, y, p.text);
    }
}

fn draw_clip_waveform(
    scene: &mut Scene,
    theme: &Theme,
    grid: Rect,
    block: Rect,
    clip: &ClipInfo,
    selected: bool,
) {
    let columns = crate::canvas::clip_waveform(block, grid, clip);
    if columns.is_empty() {
        return;
    }
    let p = &theme.palette;
    let ink = if clip.muted {
        p.text_muted
    } else if selected {
        p.panel
    } else {
        lighten(Color(clip.color), WAVEFORM_LIGHTEN)
    };
    let core = crate::canvas::clip_waveform_core(block, grid, clip);
    let outline = if core.is_empty() {
        ink
    } else {
        ink.with_alpha(WAVEFORM_OUTLINE_ALPHA)
    };
    for column in columns {
        let column = column.intersection(&grid);
        if column.is_empty() {
            continue;
        }
        fill_rect(scene, column, outline);
    }
    for column in core {
        let column = column.intersection(&grid);
        if column.is_empty() {
            continue;
        }
        fill_rect(scene, column, ink);
    }

    // **Where the take runs out**, when the block is longer than the sound in
    // it. A rule at the end and a dimmed band past it, so the empty part of a
    // block says *"the file stops here"* rather than saying nothing at all —
    // which is what it said before, and what somebody trimming against it read
    // as a broken picture. See `canvas::content_end`.
    if let Some(at) = crate::canvas::content_end(block, clip) {
        let (_, content) = crate::canvas::clip_bands(block);
        let past = Rect::new(at, content.y, (block.right() - at).max(0.0), content.height)
            .intersection(&grid);
        if !past.is_empty() {
            // The dim wash first, then the rule over its left edge.
            fill_rect(scene, past, p.window.with_alpha(0x40));
            // A centre line through the empty part: this is silence the block
            // is holding, and a line through the middle is how this program
            // draws silence everywhere else.
            fill_rect(
                scene,
                Rect::new(past.x, content.y + content.height / 2.0, past.width, 1.0)
                    .intersection(&grid),
                ink.with_alpha(0x40),
            );
        }
        let rule = Rect::new(at - 0.5, content.y, 1.0, content.height).intersection(&grid);
        if !rule.is_empty() {
            fill_rect(scene, rule, ink.with_alpha(0xb0));
        }
    }
}

/// An audio block's fades: each curve, the region above it shaded, and
/// the handles and nodes when the block is selected **or under the
/// pointer** — with the one the pointer is on lit, and a caption saying
/// how long a fade is while its handle is being dragged.
///
/// The curve is `canvas::fade_curve` — the same bend the player applies —
/// and the handles are `canvas::fade_anatomy`'s, the same rectangles the
/// pointer is tested against, so what you see is what you can grab. Drawn
/// clipped to the grid, like everything else on the block.
#[allow(clippy::too_many_arguments)]
fn draw_clip_fades(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    grid: Rect,
    block: Rect,
    clip: &ClipInfo,
    selected: bool,
    hovered: Option<crate::canvas::ClipPart>,
    fading: Option<crate::canvas::FadeEnd>,
) {
    use crate::canvas::{ClipPart, FadeEnd};
    let Some(anatomy) = crate::canvas::fade_anatomy(block, clip) else {
        return;
    };
    let p = &theme.palette;
    let (_, content) = crate::canvas::clip_bands(block);
    let visible = block.intersection(&grid);
    if visible.is_empty() {
        return;
    }
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            visible.x as f64,
            visible.y as f64,
            visible.right() as f64,
            visible.bottom() as f64,
        ),
    );
    let ink = if selected { p.panel } else { p.text };
    let shade = Color([p.window.0[0], p.window.0[1], p.window.0[2], 0x70]);
    for end in [crate::canvas::FadeEnd::In, crate::canvas::FadeEnd::Out] {
        let points = crate::canvas::fade_curve(block, clip, end);
        if points.len() < 2 {
            continue;
        }
        // The part the fade takes away: everything above the curve, from
        // the corner the fade starts at to the top of the band where it
        // ends. Shaded rather than cut out, so the waveform under it is
        // still there to be read.
        let mut region = BezPath::new();
        let (first, last) = (points[0], points[points.len() - 1]);
        region.move_to(Point::new(f64::from(first.0), f64::from(content.y)));
        for (x, y) in &points {
            region.line_to(Point::new(f64::from(*x), f64::from(*y)));
        }
        region.line_to(Point::new(f64::from(last.0), f64::from(content.y)));
        region.close_path();
        scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            shade.to_peniko(),
            None,
            &region,
        );
        let mut line = BezPath::new();
        line.move_to(Point::new(f64::from(first.0), f64::from(first.1)));
        for (x, y) in &points[1..] {
            line.line_to(Point::new(f64::from(*x), f64::from(*y)));
        }
        scene.stroke(
            &Stroke::new(1.5),
            Affine::IDENTITY,
            ink.to_peniko(),
            None,
            &line,
        );
    }
    if selected || hovered.is_some() {
        // The handles, on the block in hand and on the one under the
        // pointer: a corner mark on every take would be a mark nobody asked
        // to read, and a corner with no mark until the block is chosen is a
        // handle nobody finds — FL shows its fade handles on the clip under
        // the pointer, and so does this now. The one the pointer is on is
        // lit, so it reads as a thing to take hold of.
        let lit = |part: ClipPart| {
            hovered == Some(part) || fading.is_some_and(|end| part == ClipPart::FadeHandle(end))
        };
        for (handle, part) in [
            (anatomy.handle_in, ClipPart::FadeHandle(FadeEnd::In)),
            (anatomy.handle_out, ClipPart::FadeHandle(FadeEnd::Out)),
        ] {
            let mark = Rect::new(
                handle.x + 1.0,
                handle.y + 1.0,
                (handle.width - 2.0).max(1.0),
                (handle.height - 2.0).max(1.0),
            );
            fill_rect_rounded(scene, mark, 2.0, if lit(part) { p.accent } else { ink });
        }
        for (node, part) in [
            (anatomy.node_in, ClipPart::FadeNode(FadeEnd::In)),
            (anatomy.node_out, ClipPart::FadeNode(FadeEnd::Out)),
        ] {
            let Some(node) = node else { continue };
            let (fill, edge) = if lit(part) {
                (p.accent, ink)
            } else {
                (ink, p.accent)
            };
            fill_rect_rounded(scene, node, node.width / 2.0, fill);
            stroke_rect_rounded(scene, node, node.width / 2.0, 1.0, edge);
        }
    }
    scene.pop_layer();

    // **How long, while it is being set.** A caption beside the handle in
    // hand, outside the block's clip so it is readable on a short lane, in
    // a small plate so it reads over whatever is under it — the number a
    // fade drag is really about, which the block cannot otherwise say.
    if let Some(end) = fading {
        let caption = crate::canvas::fade_caption(clip, end);
        if let Some(text) = labels.get(&caption) {
            let handle = match end {
                FadeEnd::In => anatomy.handle_in,
                FadeEnd::Out => anatomy.handle_out,
            };
            let pad = 4.0;
            let width = text.width + pad * 2.0;
            let height = text.height + pad;
            // Above the block, and on the side of the handle the fade is
            // on, so the plate never covers the curve being shaped. Kept
            // inside the grid whichever way it is pushed.
            let x = match end {
                FadeEnd::In => handle.x,
                FadeEnd::Out => handle.right() - width,
            }
            .clamp(grid.x, (grid.right() - width).max(grid.x));
            let y = (block.y - height - 2.0).max(grid.y);
            let plate = Rect::new(x, y, width, height);
            fill_rect_rounded(scene, plate, 3.0, p.panel);
            stroke_rect_rounded(scene, plate, 3.0, 1.0, p.accent);
            draw_text_clipped(scene, text, plate, x + pad, y + pad / 2.0, p.text);
        }
    }
}

/// How far apart the overlap stripes are, in points.
const OVERLAP_STRIPE_STEP: f32 = 6.0;

/// Diagonal stripes across `shared`, the part of a row two clips both
/// claim. Clipped to the rectangle, so a stripe never leaves it.
fn draw_clip_overlap(scene: &mut Scene, theme: &Theme, overlap: &crate::canvas::ClipOverlap) {
    let shared = overlap.area;
    if shared.is_empty() {
        return;
    }
    let p = &theme.palette;
    let ink = Color([p.text.0[0], p.text.0[1], p.text.0[2], 0x60]);
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            shared.x as f64,
            shared.y as f64,
            shared.right() as f64,
            shared.bottom() as f64,
        ),
    );
    // Each stripe climbs one height across one height, from a start far
    // enough left that the first one still crosses the top-left corner.
    let mut x = shared.x - shared.height;
    while x < shared.right() {
        scene.stroke(
            &Stroke::new(1.5),
            Affine::IDENTITY,
            ink.to_peniko(),
            None,
            &vello::kurbo::Line::new(
                (x as f64, shared.bottom() as f64),
                ((x + shared.height) as f64, shared.y as f64),
            ),
        );
        x += OVERLAP_STRIPE_STEP;
    }
    // The crossfade, over the stripes: *"so it resembles the other fades but
    // just with them crossing through eachother."* The same ink and the same
    // weight as a clip's own fade curve, because it is the same kind of
    // statement — this is the envelope, and here is its shape.
    for curve in [&overlap.fade_in, &overlap.fade_out] {
        if curve.len() < 2 {
            continue;
        }
        let mut line = BezPath::new();
        line.move_to(Point::new(f64::from(curve[0].0), f64::from(curve[0].1)));
        for (x, y) in &curve[1..] {
            line.line_to(Point::new(f64::from(*x), f64::from(*y)));
        }
        scene.stroke(
            &Stroke::new(1.5),
            Affine::IDENTITY,
            p.text.to_peniko(),
            None,
            &line,
        );
    }
    scene.pop_layer();
}

/// One automation block's curve (TDD §12.1), and the handles it is edited by.
///
/// The picture is the editor: *"i want the automation graph to be a literal
/// graph drawn inside the clip."* The line goes through
/// `canvas::automation_polyline`, which evaluates the same function the
/// audio thread's values come from, and the handles are
/// `canvas::automation_block`'s — the same rectangles the pointer is tested
/// against, so what you see is what you can grab.
fn draw_automation_curve(
    scene: &mut Scene,
    theme: &Theme,
    grid: Rect,
    block: Rect,
    clip: &ClipInfo,
    ink: Color,
    lit: &[fontelle_types::PointId],
) {
    let points = crate::canvas::automation_polyline(block, clip.length, &clip.curve);
    if points.is_empty() {
        return;
    }
    let p = &theme.palette;
    let anatomy = crate::canvas::automation_block(block, clip);

    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            grid.x as f64,
            grid.y as f64,
            grid.right() as f64,
            grid.bottom() as f64,
        ),
    );

    // A guide at half, so a value can be read off the shape rather than
    // guessed. Faint: it is a ruling, not a curve.
    if anatomy.area.height >= 10.0 {
        let mid = crate::canvas::block_y_of_value(anatomy.area, 0.5);
        fill_rect(
            scene,
            Rect::new(anatomy.area.x, mid, anatomy.area.width, 1.0),
            p.grid_line,
        );
    }

    // A flat clip is a single horizontal run and still has to be visible: two
    // points at the same value make a line of zero height, which strokes to
    // nothing without a width.
    let mut path = BezPath::new();
    path.move_to((points[0].0 as f64, points[0].1 as f64));
    for (x, y) in points.iter().skip(1) {
        path.line_to((*x as f64, *y as f64));
    }
    scene.stroke(
        &Stroke::new(1.5),
        Affine::IDENTITY,
        ink.to_peniko(),
        None,
        &path,
    );

    // The points themselves, so a block with two of them reads as a segment
    // you could grab rather than as a rule drawn across the clip. Skipped on a
    // block too small for them to be anything but noise. A selected point is
    // in the accent, as a selected note is.
    if block.height >= 12.0 {
        for (id, rect) in &anatomy.handles {
            let selected = lit.contains(id);
            let dot = if selected {
                rect.inset(1.0)
            } else {
                rect.inset(2.0)
            };
            fill_rect_rounded(
                scene,
                dot,
                dot.width / 2.0,
                if selected { p.accent } else { p.text },
            );
        }
    }
    scene.pop_layer();
}

/// The arrangement's bar ruler, with the marker and the playhead on it.
fn draw_timeline_ruler(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &TimelineChrome<'_>,
) {
    let p = &theme.palette;
    let l = &chrome.layout;
    let v = &chrome.view;
    if l.ruler.is_empty() {
        return;
    }
    fill_rect(scene, l.ruler, timeline_ruler_ink(p));

    // Bars where the meter puts them, numbered as often as they fit — a
    // stride read off the song's own bar, so it does not flicker at a change.
    let label_every = label_stride(chrome.meter.bar_ticks(0) as f32 * v.pixels_per_tick);
    for (tick, number) in crate::canvas::timeline_bar_numbers(v, l.grid, chrome.meter) {
        let x = timeline_tick_to_x(v, l.grid, tick).floor();
        if x >= l.grid.x {
            fill_rect(
                scene,
                Rect::new(x, l.ruler.y, 1.0, l.ruler.height).intersection(&l.ruler),
                p.grid_line_strong,
            );
            let number = i64::from(number);
            if let Some(stride) = label_every
                && labelled_bar(number, stride)
                && let Some(text) = labels.get(&number.to_string())
            {
                draw_text_clipped(
                    scene,
                    text,
                    l.ruler,
                    x + 3.0,
                    l.ruler.y + (l.ruler.height - text.height) / 2.0,
                    p.text_muted,
                );
            }
        }
    }
    // A flag being dragged: where it would land, a line down the ruler in
    // the accent.
    if let Some(bar) = chrome.meter_moving {
        let x = timeline_tick_to_x(v, l.grid, chrome.meter.tick_of_bar(bar)).floor();
        if x >= l.grid.x {
            fill_rect(
                scene,
                Rect::new(x - 1.0, l.ruler.y, 3.0, l.ruler.height).intersection(&l.ruler),
                p.accent,
            );
            fill_rect(
                scene,
                Rect::new(x, l.grid.y, 1.0, l.grid.height).intersection(&l.grid),
                p.accent.with_alpha(0x99),
            );
        }
    }
    // Where each change really is: a pin on its bar line, with a leader
    // across to its flag — the flag sits clear of the bar's number, which
    // left the line itself unmarked (Ty, 2026-10-20). Under the flags, so
    // each flag covers the end of its own leader.
    for (bar, pin) in crate::canvas::meter_pins(v, l.grid, l.ruler, chrome.meter) {
        let ink = if chrome.meter_selected == Some(bar) {
            p.accent
        } else {
            p.accent.with_alpha(0xc0)
        };
        fill_rect(scene, pin.stem, ink.with_alpha(0x90));
        fill_rect(scene, pin.leader, ink.with_alpha(0x90));
        let h = pin.head;
        if !h.is_empty() {
            let mut point = BezPath::new();
            point.move_to(Point::new(h.x as f64, h.y as f64));
            point.line_to(Point::new(h.right() as f64, h.y as f64));
            point.line_to(Point::new((h.x + h.width / 2.0) as f64, h.bottom() as f64));
            point.close_path();
            scene.fill(
                Fill::NonZero,
                Affine::IDENTITY,
                ink.to_peniko(),
                None,
                &point,
            );
        }
    }
    // Where the signature changes: a flag on the ruler saying to what, lit
    // when it is the one the signature box is editing.
    for (bar, flag) in crate::canvas::meter_flags(v, l.grid, l.ruler, chrome.meter) {
        let lit = chrome.meter_selected == Some(bar);
        fill_rect_rounded(
            scene,
            flag,
            flag.height / 2.0,
            if lit { p.accent } else { p.panel_header },
        );
        stroke_rect_rounded(scene, flag, flag.height / 2.0, 1.0, p.accent);
        if let Some(text) = labels.get(&chrome.meter.signature_of(bar).label()) {
            draw_text_clipped(
                scene,
                text,
                flag,
                flag.x + (flag.width - text.width) / 2.0,
                flag.y + (flag.height - text.height) / 2.0,
                if lit { p.panel } else { p.text },
            );
        }
    }
    // Each key change's pin on its bar line, under its flag.
    for (bar, pin) in crate::canvas::key_pins(v, l.grid, l.ruler, chrome.meter, chrome.key_changes)
    {
        let ink = if chrome.key_selected == Some(bar) {
            p.note
        } else {
            p.note.with_alpha(0xc0)
        };
        fill_rect(scene, pin.stem, ink.with_alpha(0x90));
        fill_rect(scene, pin.leader, ink.with_alpha(0x90));
        let h = pin.head;
        if !h.is_empty() {
            let mut point = BezPath::new();
            point.move_to(Point::new(h.x as f64, h.y as f64));
            point.line_to(Point::new(h.right() as f64, h.y as f64));
            point.line_to(Point::new((h.x + h.width / 2.0) as f64, h.bottom() as f64));
            point.close_path();
            scene.fill(
                Fill::NonZero,
                Affine::IDENTITY,
                ink.to_peniko(),
                None,
                &point,
            );
        }
    }
    // Where the key changes: a flag beside the signature's, in the note
    // colour so the two kinds read apart, lit when the key boxes edit it.
    for (bar, flag) in
        crate::canvas::key_flags(v, l.grid, l.ruler, chrome.meter, chrome.key_changes)
    {
        let lit = chrome.key_selected == Some(bar);
        let ink = p.note;
        fill_rect_rounded(
            scene,
            flag,
            flag.height / 2.0,
            if lit { ink } else { p.panel_header },
        );
        stroke_rect_rounded(scene, flag, flag.height / 2.0, 1.0, ink);
        let Some(change) = chrome.key_changes.iter().find(|c| c.bar == bar) else {
            continue;
        };
        if let Some(text) = labels.get(&change.label()) {
            draw_text_clipped(
                scene,
                text,
                flag,
                flag.x + (flag.width - text.width) / 2.0,
                flag.y + (flag.height - text.height) / 2.0,
                if lit { p.panel } else { p.text },
            );
        }
    }
    // Zoomed in past the point where a bar fits, the beats are numbered too.
    for (tick, name) in crate::canvas::timeline_beat_labels(v, l.grid, chrome.meter) {
        let x = timeline_tick_to_x(v, l.grid, tick).floor();
        if x < l.grid.x {
            continue;
        }
        fill_rect(
            scene,
            Rect::new(
                x,
                l.ruler.bottom() - l.ruler.height / 3.0,
                1.0,
                l.ruler.height / 3.0,
            )
            .intersection(&l.ruler),
            p.grid_line_strong,
        );
        if let Some(text) = labels.get(&name) {
            draw_text_clipped(
                scene,
                text,
                l.ruler,
                x + 3.0,
                l.ruler.y + (l.ruler.height - text.height) / 2.0,
                p.text_muted,
            );
        }
    }

    // The selection on the ruler itself, where the drag that made it was:
    // a solid strip, so it reads as a thing you can take hold of again.
    if let Some((from, to)) = chrome.loop_range {
        let x0 = timeline_tick_to_x(v, l.grid, from).max(l.grid.x);
        let x1 = timeline_tick_to_x(v, l.grid, to).min(l.grid.right());
        let strip = Rect::new(
            x0,
            l.ruler.y + 2.0,
            (x1 - x0).max(0.0),
            (l.ruler.height - 4.0).max(0.0),
        )
        .intersection(&l.ruler);
        if !strip.is_empty() {
            fill_rect_rounded(scene, strip, 2.0, p.selection);
            fill_rect(
                scene,
                Rect::new(strip.x, strip.y, 2.0, strip.height),
                p.accent,
            );
            fill_rect(
                scene,
                Rect::new(strip.right() - 2.0, strip.y, 2.0, strip.height),
                p.accent,
            );
        }
    }

    // The take as it is being recorded — *"i can see the clip being recorded
    // in the arrangement as im recording"*. A band one row tall at the foot of
    // the grid, which is where the row it becomes will be added, and drawn in
    // the record colour so that it cannot be mistaken for a clip that is
    // already there.
    if let Some((from, to)) = chrome.recording {
        let x0 = timeline_tick_to_x(v, l.grid, from).max(l.grid.x);
        let x1 = timeline_tick_to_x(v, l.grid, to).min(l.grid.right());
        let height = v.lane_height.min(l.grid.height);
        let band = Rect::new(
            x0,
            l.grid.bottom() - height,
            // Never nothing: the instant recording starts, the band is a
            // sliver rather than absent, or the first thing you see is the
            // window not reacting.
            (x1 - x0).max(2.0),
            height,
        )
        .intersection(&l.grid);
        if !band.is_empty() {
            fill_rect_rounded(scene, band, theme.metrics.corner_radius, p.meter_peak);
            stroke_rect_rounded(
                scene,
                band.inset(0.5),
                theme.metrics.corner_radius,
                1.0,
                p.accent,
            );
            if let Some(text) = labels.get(RECORDING) {
                draw_text_clipped(
                    scene,
                    text,
                    band,
                    band.x + 4.0,
                    band.y + (band.height - text.height) / 2.0,
                    p.panel,
                );
            }
        }
    }

    for (at, colour, flag) in [
        (chrome.marker_tick, p.accent, true),
        (chrome.playhead_tick, p.playhead, false),
    ] {
        let x = timeline_tick_to_x(v, l.grid, at);
        if x < l.grid.x || x > l.grid.right() {
            continue;
        }
        fill_rect(
            scene,
            Rect::new(
                x - if flag { 0.0 } else { 1.0 },
                l.ruler.y,
                if flag { 1.0 } else { 2.0 },
                l.ruler.height,
            ),
            colour,
        );
        if flag {
            fill_rect(
                scene,
                Rect::new(x, l.ruler.y, MARKER_FLAG_WIDTH, MARKER_FLAG_HEIGHT)
                    .intersection(&l.ruler),
                colour,
            );
        }
        // And down the grid, so a block's position against the playhead is
        // readable without looking back up at the ruler.
        fill_rect(
            scene,
            Rect::new(
                x - if flag { 0.0 } else { 1.0 },
                l.grid.y,
                if flag { 1.0 } else { 2.0 },
                l.grid.height,
            )
            .intersection(&l.grid),
            colour,
        );
    }

    fill_rect(
        scene,
        Rect::new(l.ruler.x, l.ruler.bottom() - 1.0, l.ruler.width, 1.0),
        p.border,
    );
}

/// A glyph centred in `rect`, or a glyph with `word` after it, the pair
/// centred — a chip that reads as one thing rather than an icon with a
/// caption bolted on. The glyph is the height of the text, so the row stays
/// the row's height.
fn draw_glyph_and_word(
    scene: &mut Scene,
    icon: crate::icon::Icon,
    word: Option<&TextLayout>,
    rect: Rect,
    ink: Color,
) {
    const GAP: f32 = 5.0;
    let side = (rect.height - 10.0).clamp(8.0, 16.0);
    let word_width = word.map_or(0.0, |text| text.width);
    let whole = side
        + if word.is_some() {
            GAP + word_width
        } else {
            0.0
        };
    let x = rect.x + ((rect.width - whole) / 2.0).max(2.0);
    draw_icon(
        scene,
        icon,
        Rect::new(x, rect.y + (rect.height - side) / 2.0, side, side),
        ink,
    );
    if let Some(text) = word {
        draw_text_clipped(
            scene,
            text,
            rect,
            x + side + GAP,
            rect.y + (rect.height - text.height) / 2.0,
            ink,
        );
    }
}

fn draw_browser(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &BrowserChrome<'_>,
    status: &str,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let l = &chrome.layout;

    // The mode switch, above everything: the search filters whichever list is
    // showing, so this is the thing that has to be read first.
    for (mode, rect) in l.tabs.iter().map(|(mode, rect)| (*mode, *rect)) {
        if rect.is_empty() {
            continue;
        }
        let on = chrome.mode == mode;
        let lit = chrome.hover == Some(BrowserHit::Mode(mode));
        fill_rect_rounded(
            scene,
            rect,
            m.corner_radius,
            if on {
                p.accent
            } else if lit {
                p.border
            } else {
                p.window
            },
        );
        // The glyph, and the word beside it only when the tab can hold
        // both (`tab_shows_word`): five words across the sidebar were five
        // clipped words. The tooltip says the word the rest of the time.
        let ink = if on { p.panel } else { p.text };
        let word = crate::canvas::tab_shows_word(rect.width)
            .then(|| labels.get(mode.label()))
            .flatten();
        draw_glyph_and_word(scene, mode.icon(), word, rect, ink);
    }

    // Which kind of file the Import tab is showing. A button each rather than
    // one that cycles, because every answer is worth being able to see and
    // press directly — a chip saying "MIDI" leaves "and what else?" unasked.
    // Read off the layout, which reads off `FolderKind::ALL`.
    for (kind, rect) in l.kinds.iter().map(|(kind, rect)| (*kind, *rect)) {
        if rect.is_empty() {
            continue;
        }
        let on = chrome.import_kind == kind;
        let lit = chrome.hover == Some(BrowserHit::Kind(kind));
        fill_rect_rounded(
            scene,
            rect,
            m.corner_radius,
            if on {
                p.accent
            } else if lit {
                p.border
            } else {
                p.panel
            },
        );
        let ink = if on { p.panel } else { p.text };
        draw_glyph_and_word(
            scene,
            crate::canvas::kind_icon(kind),
            labels.get(kind.tab_label()),
            rect,
            ink,
        );
    }

    // The two project-level actions, in the mode that has them.
    for (rect, caption, what, icon) in [
        (
            l.new_project,
            NEW_PROJECT,
            BrowserHit::NewProject,
            crate::icon::Icon::NewFile,
        ),
        (
            l.export,
            EXPORT,
            BrowserHit::Export,
            crate::icon::Icon::ArrowDown,
        ),
    ] {
        if rect.is_empty() {
            continue;
        }
        let lit = chrome.hover == Some(what);
        fill_rect_rounded(
            scene,
            rect,
            m.corner_radius,
            if lit { p.accent } else { p.border },
        );
        draw_captioned_icon(
            scene,
            labels,
            icon,
            caption,
            rect,
            if lit { p.panel } else { p.text },
        );
    }

    // The Projects tab's sort button, at the end of the search row.
    if !l.sort.is_empty() {
        let lit = chrome.hover == Some(BrowserHit::Sort);
        fill_rect_rounded(
            scene,
            l.sort,
            m.corner_radius,
            if lit { p.accent } else { p.border },
        );
        let inset = (l.sort.height * 0.22).round();
        draw_icon(
            scene,
            crate::icon::Icon::Sliders,
            Rect::new(
                l.sort.x + inset,
                l.sort.y + inset,
                l.sort.width - inset * 2.0,
                l.sort.height - inset * 2.0,
            ),
            if lit { p.panel } else { p.text },
        );
    }

    // The search field: a field like any other while it has the keyboard,
    // so the caret is where the caret is and a press can move it.
    if !l.search.is_empty()
        && let Some(field) = &chrome.search_field
    {
        draw_text_field(scene, theme, labels, l.search, field);
    } else if !l.search.is_empty() {
        fill_rect_rounded(scene, l.search, 3.0, p.window);
        if chrome.searching {
            scene.stroke(
                &Stroke::new(1.0),
                Affine::IDENTITY,
                p.accent.to_peniko(),
                None,
                &rounded(l.search, 3.0),
            );
        }
        let shown = if chrome.query.is_empty() {
            search_hint(chrome.mode)
        } else {
            chrome.query
        };
        if let Some(text) = labels.get(shown) {
            draw_text_clipped(
                scene,
                text,
                l.search,
                l.search.x + 6.0,
                l.search.y + (l.search.height - text.height) / 2.0,
                if chrome.query.is_empty() {
                    p.text_muted
                } else {
                    p.text
                },
            );
            if chrome.searching && !chrome.query.is_empty() {
                fill_rect(
                    scene,
                    Rect::new(
                        l.search.x + 7.0 + text.width,
                        l.search.y + 3.0,
                        1.0,
                        (l.search.height - 6.0).max(0.0),
                    )
                    .intersection(&l.search),
                    p.accent,
                );
            }
        }
    }

    let hover_file = match chrome.hover {
        Some(BrowserHit::File(index)) => Some(index),
        _ => None,
    };
    let hover_preset = match chrome.hover {
        Some(BrowserHit::Preset(index)) => Some(index),
        _ => None,
    };

    // Parallel to the settings list, empty in every other mode — so a
    // soundfont row draws no control.
    let settings_controls = chrome.settings_controls;
    let mut list = |area: Rect,
                    rows: &[(usize, Rect)],
                    entries: &[LibraryEntry],
                    selected: Option<usize>,
                    hovered: Option<usize>,
                    focused: Option<usize>| {
        if area.is_empty() {
            return;
        }
        fill_rect(scene, area, p.window);
        // Clipped to the list: while it glides, a row is half out of it.
        clip_to(scene, area);
        for (index, rect) in rows {
            let Some(entry) = entries.get(*index) else {
                continue;
            };
            if Some(*index) == selected {
                fill_rect(scene, *rect, p.selection);
                // A bar down the left edge as well as the wash, because the
                // selection colour alone is easy to miss on a list of forty.
                fill_rect(scene, Rect::new(rect.x, rect.y, 2.0, rect.height), p.accent);
            } else if hovered == Some(*index) {
                fill_rect(scene, *rect, p.row_accidental);
            }
            // Where the arrow keys are, drawn as an outline so it can sit on
            // top of the row that is playing without either mark hiding the
            // other — *"go through the selected instruments with arrow keys
            // after it being clicked on to focus it"*.
            if focused == Some(*index) {
                stroke_rect_rounded(scene, rect.inset(1.0), 2.0, 1.0, p.accent);
            }
            let detail = labels.get(&entry.detail);
            let detail_width = detail.map_or(0.0, |d| d.width);
            // A folder gets a glyph, and the row's text starts after it. A
            // list where a folder and a soundfont look the same is a list you
            // have to click to find out what you are looking at — which is the
            // report this whole feature answers.
            let glyph = match entry.kind {
                LibraryKind::Folder => Some(crate::icon::Icon::Folder),
                LibraryKind::Up => Some(crate::icon::Icon::ArrowUp),
                // A heading over a run of search hits: which soundfont they
                // are in. Given the folder glyph, because that is what it is
                // saying — "these came from in here".
                LibraryKind::Group => Some(crate::icon::Icon::Folder),
                LibraryKind::File => None,
            };
            // And a band behind it, so a list of hits from four soundfonts
            // reads as four groups rather than as one long list with some
            // grey rows in it.
            if entry.kind == LibraryKind::Group {
                fill_rect(scene, *rect, p.panel_header);
            }
            let indent = match glyph {
                Some(icon) => {
                    let side = (rect.height * 0.55).min(rect.width);
                    draw_icon(
                        scene,
                        icon,
                        Rect::new(
                            rect.x + 4.0,
                            rect.y + (rect.height - side) / 2.0,
                            side,
                            side,
                        ),
                        p.text_muted,
                    );
                    side + 6.0
                }
                None => 0.0,
            };
            if let Some(text) = labels.get(&entry.name) {
                // Clipped to the room left beside the size, not to the whole
                // row: a long soundfont name has to stop, not overprint.
                let column = name_column(rect.inset(0.0), detail_width);
                draw_text_clipped(
                    scene,
                    text,
                    column,
                    column.x + 5.0 + indent,
                    rect.y + (rect.height - text.height) / 2.0,
                    // A folder is a place, not a thing you can put on a
                    // channel; the muted ink says so without a second column.
                    if entry.kind == LibraryKind::File {
                        p.text
                    } else {
                        p.text_muted
                    },
                );
            }
            if let Some(detail) = detail {
                let x = rect.right() - detail.width - 5.0;
                draw_text_clipped(
                    scene,
                    detail,
                    *rect,
                    x,
                    rect.y + (rect.height - detail.height) / 2.0,
                    p.text_muted,
                );
            }
            // A settings row's control, over the right of the row: the groove a
            // number is dragged along, the pill a switch is, the caret a choice
            // drops from. The value text above sits in the gutter clear of it.
            if let Some(control) = settings_controls.get(*index) {
                draw_setting_control(scene, p, m, control, *rect);
            }
        }
        scene.pop_layer();
    };
    list(
        l.files,
        &l.file_rows,
        chrome.files,
        chrome.selected_file,
        hover_file,
        chrome.focus_setting.or(chrome.focus_file),
    );
    list(
        l.presets,
        &l.preset_rows,
        chrome.presets,
        chrome.selected_preset,
        hover_preset,
        chrome.focus_preset,
    );
    // A list longer than its room wears the menus' thumb, so a folder of four
    // hundred files does not look like a folder of fifteen and there is
    // something to drag to reach the end of it.
    for bar in [l.file_bar, l.preset_bar].into_iter().flatten() {
        fill_rect_rounded(
            scene,
            bar.thumb,
            bar.thumb.width / 2.0,
            p.text_muted.with_alpha(0xa0),
        );
    }

    // The status line: where the bank is, or what just went wrong. Its own row
    // rather than a strip drawn over the bottom of the preset list, because a
    // folder path on top of a list of presets is two things at once.
    if !status.is_empty()
        && let Some(text) = labels.get(status)
    {
        draw_text_clipped(
            scene,
            text,
            l.status,
            l.status.x + 4.0,
            l.status.y + (l.status.height - text.height) / 2.0,
            p.text_muted,
        );
    }

    // And the two things a person needs to do with a folder: look in it, and
    // change which one it is. Pinned to the bottom of the panel, because on a
    // first run the bank is empty, the lists above are empty, and these are the
    // only things worth clicking.
    for (rect, caption, what, icon) in [
        (
            l.open_folder,
            if l.mode == crate::canvas::BrowserMode::Settings {
                OPEN_CONFIG_FOLDER
            } else {
                OPEN_FOLDER
            },
            BrowserHit::OpenFolder(l.mode),
            crate::icon::Icon::Folder,
        ),
        (
            l.choose_folder,
            CHOOSE_FOLDER,
            BrowserHit::ChooseFolder(l.mode),
            crate::icon::Icon::Route,
        ),
    ] {
        if rect.is_empty() {
            continue;
        }
        let lit = chrome.hover == Some(what);
        fill_rect_rounded(
            scene,
            rect,
            theme.metrics.corner_radius,
            if lit { p.accent } else { p.border },
        );
        draw_captioned_icon(
            scene,
            labels,
            icon,
            caption,
            rect,
            if lit { p.panel } else { p.text },
        );
    }
}

/// A settings row's control, drawn over the right of the row.
///
/// The value text (the row's `detail`) is already drawn in the gutter to the
/// right; this adds the thing you *touch* — so a number reads as a slider, a
/// choice as a drop-down, a switch as a switch, rather than as a value you
/// click to step. A heading and a button draw nothing extra: a button's whole
/// row is the target, and its caption is its `detail`.
fn draw_setting_control(
    scene: &mut Scene,
    p: &crate::theme::Palette,
    m: &crate::theme::Metrics,
    control: &crate::canvas::SettingControl,
    row: Rect,
) {
    use crate::canvas::SettingControl;
    let area = crate::canvas::setting_control_rect(row, m);
    if area.is_empty() {
        return;
    }
    match control {
        SettingControl::Heading | SettingControl::Button { .. } => {}
        SettingControl::Slider { fraction } => {
            let groove = crate::canvas::setting_slider_groove(area, m);
            if groove.is_empty() {
                return;
            }
            let radius = groove.height / 2.0;
            // The unfilled groove, then the fill up to the handle — the same
            // read as a fader: how far along says the value at a glance.
            fill_rect_rounded(scene, groove, radius, p.border);
            let handle_x = crate::canvas::setting_slider_x_of(area, *fraction);
            let filled = Rect::new(
                groove.x,
                groove.y,
                (handle_x - groove.x).max(0.0),
                groove.height,
            );
            if !filled.is_empty() {
                fill_rect_rounded(scene, filled, radius, p.accent);
            }
            // A grip at the handle, tall enough to aim at — a groove alone is a
            // reading, and this says it is a thing you drag.
            let grip_w = 4.0_f32.min(area.width);
            let grip_h = (row.height * 0.5).min(row.height);
            let grip = Rect::new(
                (handle_x - grip_w / 2.0).clamp(area.x, area.right() - grip_w),
                row.y + (row.height - grip_h) / 2.0,
                grip_w,
                grip_h,
            );
            fill_rect_rounded(scene, grip, grip_w / 2.0, p.text);
        }
        SettingControl::Switch { on } => {
            // A pill with the knob at one end or the other, lit when on. Just
            // left of the value gutter, where the "On"/"Off" is written, so the
            // two do not overlap. The groove's right edge is that divider.
            let divider = crate::canvas::setting_slider_groove(area, m).right();
            let track_w = (m.row_height * 1.4).min(area.width);
            let track_h = (m.row_height * 0.5).clamp(2.0, row.height);
            let track = Rect::new(
                (divider - track_w).max(area.x),
                row.y + (row.height - track_h) / 2.0,
                track_w,
                track_h,
            );
            let radius = track_h / 2.0;
            fill_rect_rounded(scene, track, radius, if *on { p.accent } else { p.border });
            let knob = track_h - 2.0;
            let knob_x = if *on {
                track.right() - knob - 1.0
            } else {
                track.x + 1.0
            };
            fill_rect_rounded(
                scene,
                Rect::new(knob_x, track.y + 1.0, knob, knob),
                knob / 2.0,
                if *on { p.panel } else { p.text_muted },
            );
        }
        // A pencil where a choice has its caret: the value beside it is
        // words you type, and a press opens the prompt they are typed in.
        SettingControl::Text { .. } => {
            let divider = crate::canvas::setting_slider_groove(area, m).right();
            let side = (row.height * 0.45).min(area.width);
            let pencil = Rect::new(
                divider - side,
                row.y + (row.height - side) / 2.0,
                side,
                side,
            );
            draw_icon(scene, crate::icon::Icon::Pencil, pencil, p.text_muted);
        }
        SettingControl::Choice { .. } => {
            // A caret just left of the value gutter, saying the value beside it
            // drops down — the same mark the other drop-down rows here wear.
            let divider = crate::canvas::setting_slider_groove(area, m).right();
            let side = (row.height * 0.4).min(area.width);
            let caret = Rect::new(
                divider - side,
                row.y + (row.height - side) / 2.0,
                side,
                side,
            );
            draw_icon(scene, crate::icon::Icon::Chevron, caret, p.text_muted);
        }
    }
}

/// The placeholder in the empty search box, in one place for the same reason
/// [`ADD_CHANNEL`] is.
/// What the empty search box says, per mode.
///
/// **It said "search soundfonts" over the projects list**, which is the same
/// conflation the folder buttons and the panel heading had: three lists in one
/// panel, and one of them naming all three. The box does filter projects, so
/// the placeholder was not only wrong, it talked somebody out of using a
/// control that worked.
pub fn search_hint(mode: crate::canvas::BrowserMode) -> &'static str {
    match mode {
        crate::canvas::BrowserMode::Sounds => SEARCH_HINT,
        crate::canvas::BrowserMode::Projects => "search projects\u{2026}",
        crate::canvas::BrowserMode::Import => "search this folder\u{2026}",
        // There is no box in this mode — see `browser_layout_for` — but a
        // function over an enum answers for every case of it.
        crate::canvas::BrowserMode::Settings => "search settings\u{2026}",
        crate::canvas::BrowserMode::Presets => "search presets\u{2026}",
    }
}

pub const SEARCH_HINT: &str = "search soundfonts\u{2026}";

/// The browser footer's captions, in one place for the same reason.
pub const OPEN_FOLDER: &str = "Open folder";
/// The same button in the settings tab, where the folder it opens is the one
/// the settings file itself lives in — worth naming, since it is the only
/// folder in that mode and "Open folder" would be a question rather than a
/// caption.
pub const OPEN_CONFIG_FOLDER: &str = "Settings folder";
/// And on the button that makes a project, in the mode that has one.
pub const NEW_PROJECT: &str = "New";
/// And on the one that bounces it to a WAV.
pub const EXPORT: &str = "Export";
pub const CHOOSE_FOLDER: &str = "Change\u{2026}";

/// The strip down the left-hand side: a keyboard, or a list of names.
///
/// **Every key gets a band of the same height**, in both views. That is the fix
/// for *"single white keys wont be as tall as other white keys... the e key is
/// smaller"*: the first draft drew a real keyboard, with the naturals running
/// the full width and the accidentals sitting short on top of them, so the
/// white left over beside C# read as part of C's key and C looked half again as
/// tall as E. A side view of a piano does look like that. A grid whose rows are
/// all the same height does not, and the strip is a label for the grid.
///
/// The two views differ in what is *in* the band. The piano keeps the black
/// and white of a keyboard, which is how you find your place on a melodic
/// instrument; the list drops it for the name of whatever is on the key, which
/// is the only thing that helps on a drum kit — see [`KeyStyle`].
///
/// [`KeyStyle`]: crate::canvas::KeyStyle
#[allow(clippy::too_many_arguments)]
fn draw_keyboard(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    l: &RollLayout,
    v: &RollView,
    map: &crate::document::KeyMap,
    live: u128,
    style: crate::canvas::KeyStyle,
) {
    use crate::canvas::KeyStyle;
    let p = &theme.palette;
    if l.keys.is_empty() {
        return;
    }
    fill_rect(
        scene,
        l.keys,
        if style == KeyStyle::Piano {
            p.key_white
        } else {
            p.panel
        },
    );

    for key in visible_keys(v, l.grid) {
        // The same snapped rectangle the grid's rows and the notes use, so a
        // key lines up with the row it names at every zoom.
        let row = crate::canvas::key_row(v, l.grid, key.clamp(0, 127) as u8);
        let row = Rect::new(l.keys.x, row.y, l.keys.width, row.height).intersection(&l.keys);
        if row.is_empty() {
            continue;
        }
        let plays = map.plays(key.clamp(0, 127) as u8);
        // A key a MIDI keyboard is holding down. Lit in the accent, whether or
        // not the instrument plays it: a key that is down is a fact about the
        // hands, and a dead key that lights is how you find out it is dead.
        let down = (0..=127).contains(&key) && live & (1u128 << key) != 0;
        let accidental = is_accidental(key);

        // The band itself.
        let ink = match (down, plays, style, accidental) {
            (true, _, _, _) => p.accent,
            // The whole key, not a shade of it. A drum kit is mostly dead
            // keys, and the four that work have to be the thing you see.
            (_, false, _, _) => p.key_dead,
            (_, _, KeyStyle::Piano, true) => p.key_black,
            (_, _, KeyStyle::Piano, false) => p.key_white,
            // The list has no black keys: every row is a name on the same
            // ground, and the octave stripe below is what counts them.
            (_, _, KeyStyle::Names, _) => p.panel_header,
        };
        fill_rect(scene, row, ink);
        if style == KeyStyle::Piano && accidental && !down && plays {
            // The black key is still short, which keeps the picture a
            // keyboard — but the band it sits in is the same height as every
            // other band, which is the whole point.
            fill_rect(
                scene,
                Rect::new(row.x, row.y, row.width * 0.62, row.height).intersection(&l.keys),
                p.key_black,
            );
        }
        // A hairline under **every** key, not only the naturals: it is what
        // makes the rows read as even bands rather than as a keyboard.
        fill_rect(
            scene,
            Rect::new(row.x, row.bottom() - 1.0, row.width, 1.0).intersection(&l.keys),
            p.border,
        );

        // The name of the thing on this key, when the instrument has one —
        // `Snare` rather than `D1`, which is the whole reason a kit is
        // writable without playing every row to find out what it does. It
        // takes precedence over the octave name: on a key that has both,
        // "Snare" is the useful half. In the list view every row is named,
        // falling back to the note when the instrument has nothing to say.
        let named = map.name(key.clamp(0, 127) as u8);
        let octave = (key % 12 == 0).then(|| key_name(key));
        if key % 12 == 0 {
            fill_rect(
                scene,
                Rect::new(row.x, row.y, 3.0, row.height).intersection(&l.keys),
                p.accent,
            );
        }
        let caption = match style {
            KeyStyle::Piano => named.map(str::to_string).or(octave),
            KeyStyle::Names => named.map(str::to_string).or_else(|| Some(key_name(key))),
        };
        let Some(caption) = caption else {
            continue;
        };
        // A line box is a little taller than the ink in it, so a name is
        // allowed to be marginally taller than its row before it is dropped —
        // otherwise the keyboard is never labelled at any zoom anyone actually
        // uses.
        if let Some(text) = labels.get(&caption)
            && row.height >= text.height - 3.0
        {
            draw_text_clipped(
                scene,
                text,
                row,
                row.x + 6.0,
                row.y + (row.height - text.height) / 2.0,
                match (plays, style, accidental) {
                    (false, _, _) => p.text_muted,
                    (_, KeyStyle::Names, _) => p.text,
                    // On a black key the ink has to be the light one.
                    (_, KeyStyle::Piano, true) => p.key_white,
                    (_, KeyStyle::Piano, false) => p.key_black,
                },
            );
        }
    }
    // A border between the strip and the grid, so they read as two things.
    fill_rect(
        scene,
        Rect::new(l.keys.right() - 1.0, l.keys.y, 1.0, l.keys.height),
        p.border,
    );
}

/// The bar ruler across the top.
fn draw_ruler_strip(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    l: &RollLayout,
    v: &RollView,
    chrome: &RollChrome<'_>,
) {
    let p = &theme.palette;
    if l.ruler.is_empty() {
        return;
    }
    fill_rect(scene, l.ruler, p.panel_header);

    let ticks = visible_ticks(v, l.grid);
    // Numbered only when the numbers would not collide — at a zoom where two
    // bars are eight pixels apart, a wall of digits is less legible than none.
    let label_every =
        label_stride(chrome.meter.bar_ticks_at(ticks.start.max(0)) as f32 * v.pixels_per_tick);
    // The bars where the song's meter puts them, numbered from the clip's
    // first, as the clip sees them.
    for (tick, line) in
        crate::canvas::clip_meter_lines(chrome.meter.meter(), chrome.meter.start(), ticks.clone())
    {
        let fontelle_types::MeterLine::Bar(n) = line else {
            continue;
        };
        let x = tick_to_x(v, l.grid, tick).floor();
        if x < l.grid.x {
            continue;
        }
        fill_rect(
            scene,
            Rect::new(x, l.ruler.y, 1.0, l.ruler.height).intersection(&l.ruler),
            p.grid_line_strong,
        );
        // One-based, because bar 1 is where a musician says a song starts.
        let number = i64::from(n) + 1;
        if let Some(stride) = label_every
            && labelled_bar(number, stride)
            && let Some(text) = labels.get(&number.to_string())
        {
            draw_text_clipped(
                scene,
                text,
                l.ruler,
                x + 3.0,
                l.ruler.y + (l.ruler.height - text.height) / 2.0,
                p.text_muted,
            );
        }
    }

    // The time selection, the same strip the arrangement's ruler draws, in
    // this clip's own ticks. Clipped to the grid: a selection that runs past
    // the clip's end is drawn to the edge and no further.
    if let Some((from, to)) = chrome.loop_range {
        let x0 = tick_to_x(v, l.grid, from).max(l.grid.x);
        let x1 = tick_to_x(v, l.grid, to).min(l.grid.right());
        let strip = Rect::new(
            x0,
            l.ruler.y + 2.0,
            (x1 - x0).max(0.0),
            (l.ruler.height - 4.0).max(0.0),
        )
        .intersection(&l.ruler);
        if !strip.is_empty() {
            fill_rect_rounded(scene, strip, 2.0, p.selection);
            fill_rect(
                scene,
                Rect::new(strip.x, strip.y, 2.0, strip.height),
                p.accent,
            );
            fill_rect(
                scene,
                Rect::new(strip.right() - 2.0, strip.y, 2.0, strip.height),
                p.accent,
            );
        }
        let band = Rect::new(x0, l.grid.y, (x1 - x0).max(0.0), l.grid.height).intersection(&l.grid);
        if !band.is_empty() {
            fill_rect(scene, band, p.selection);
        }
    }

    // The time marker's flag, and the playhead's, in the ruler where a person
    // looks for them. The flag is what makes the ruler visibly a thing you
    // click rather than a row of numbers.
    if let Some(tick) = chrome.marker_tick {
        let x = tick_to_x(v, l.grid, tick);
        if x >= l.grid.x && x <= l.grid.right() {
            fill_rect(
                scene,
                Rect::new(x, l.ruler.y, 1.0, l.ruler.height),
                p.accent,
            );
            fill_rect(
                scene,
                Rect::new(x, l.ruler.y, MARKER_FLAG_WIDTH, MARKER_FLAG_HEIGHT)
                    .intersection(&l.ruler),
                p.accent,
            );
        }
    }
    if let Some(tick) = chrome.playhead_tick {
        let x = tick_to_x(v, l.grid, tick);
        if x >= l.grid.x && x <= l.grid.right() {
            fill_rect(
                scene,
                Rect::new(x - 1.0, l.ruler.y, 2.0, l.ruler.height),
                p.playhead,
            );
        }
    }

    fill_rect(
        scene,
        Rect::new(l.ruler.x, l.ruler.bottom() - 1.0, l.ruler.width, 1.0),
        p.border,
    );
}

/// How many bars apart the ruler's numbers should be, or `None` when even the
/// widest spacing would crowd them.
///
/// Middle C is key 60 and is called C4, so the octave number is `key / 12 - 1`.
pub fn key_name(key: i32) -> String {
    const NAMES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    format!(
        "{}{}",
        NAMES[key.rem_euclid(12) as usize],
        key.div_euclid(12) - 1
    )
}

/// Whether bar `number` (one-based) gets written on the ruler at `stride`.
///
/// Its own function because the obvious spelling is wrong: `number % stride ==
/// 1` reads correctly and is `0 == 1` for a stride of one, so the common case —
/// every bar numbered — numbered none of them. Found by looking at the window.
pub fn labelled_bar(number: i64, stride: i64) -> bool {
    stride > 0 && (number - 1).rem_euclid(stride) == 0
}

/// The room a row's first column has, given how wide its second one is.
///
/// A soundfont called `Bread Breads Distortion Guitar v2.1` in a 248-pixel
/// panel is the normal case, and clipping its name to the whole row draws it
/// straight through the size at the other end.
pub fn name_column(row: Rect, detail_width: f32) -> Rect {
    Rect::new(row.x, row.y, row.width - detail_width - ROW_GAP, row.height).clamped()
}

/// Between a row's two columns.
const ROW_GAP: f32 = 10.0;

/// The bar numbers to write, given how many pixels one bar is.
///
/// About thirty pixels is the narrowest a two- or three-digit number can be
/// written in without touching the next one.
pub fn label_stride(bar_px: f32) -> Option<i64> {
    if !bar_px.is_finite() || bar_px <= 0.0 {
        return None;
    }
    [1i64, 2, 4, 8, 16, 32]
        .into_iter()
        .find(|&stride| bar_px * stride as f32 >= 30.0)
}

/// Whether `key` is a black note. The pattern repeats every octave and C is 0.
fn is_accidental(key: i32) -> bool {
    matches!(key.rem_euclid(12), 1 | 3 | 6 | 8 | 10)
}

/// Draws a laid-out string with its top-left at `(x, y)`.
pub fn draw_text(scene: &mut Scene, text: &TextLayout, x: f32, y: f32, color: Color) {
    for run in &text.runs {
        scene
            .draw_glyphs(&run.font)
            .font_size(run.font_size)
            .brush(color.to_peniko())
            .transform(Affine::translate((x as f64, y as f64)))
            .draw(Fill::NonZero, run.glyphs.iter().copied());
    }
}

/// [`fill_rect`] with rounded corners — every chip, switch and button here.
/// An outline around a rounded rectangle, drawn *inside* its own edge.
///
/// The `+` column and the options panel both need to read as "a thing with a
/// boundary" rather than as a patch of a slightly different background — a
/// panel with no border on this theme sits four steps from the window colour
/// and disappears.
/// The text cursor after a name being typed into.
///
/// A one-pixel bar, which is what the search box has drawn since it was
/// written — one shape for "the keyboard is going here", wherever it is.
/// The caret and the selection of an inline rename, over the name in
/// `field` whose text starts at `text_x`.
///
/// With no marks — a caller that knows a rename is on but not where the
/// caret is — the caret goes at the end of the text, which is where it was
/// always drawn before the marks existed. The selection is a wash over the
/// text rather than an inversion, the same as the name prompt's, and the
/// caret is not drawn while there is one: a caret inside a highlighted range
/// is two claims about where typing goes.
fn draw_rename_marks(
    scene: &mut Scene,
    theme: &Theme,
    field: Rect,
    text_x: f32,
    text_width: f32,
    marks: Option<RenameMarks>,
) {
    let p = &theme.palette;
    let Some(marks) = marks else {
        draw_caret(scene, p.accent, field, text_x + text_width);
        return;
    };
    if let Some((from, to)) = marks.selection {
        let wash = Rect::new(
            text_x + from,
            field.y + 2.0,
            (to - from).max(0.0),
            (field.height - 4.0).max(0.0),
        )
        .intersection(&field);
        fill_rect(scene, wash, p.selection);
        return;
    }
    if marks.caret_on {
        draw_caret(scene, p.accent, field, text_x + marks.caret_x);
    }
}

fn draw_caret(scene: &mut Scene, color: Color, field: Rect, x: f32) {
    // On the pixel grid: a one-pixel line at a measured, fractional x is
    // two half-covered columns on every rasteriser, and *which* two differs
    // between them — Metal's caret failed the headless test Vulkan's passed.
    // A caret is a pixel column, so it is put on one.
    let x = x.round();
    fill_rect(
        scene,
        Rect::new(x, field.y + 3.0, 1.0, (field.height - 6.0).max(0.0)).intersection(&field),
        color,
    );
}

fn stroke_rect_rounded(scene: &mut Scene, r: Rect, radius: f32, width: f32, color: Color) {
    if r.is_empty() || width <= 0.0 {
        return;
    }
    scene.stroke(
        &Stroke::new(width as f64),
        Affine::IDENTITY,
        color.to_peniko(),
        None,
        &rounded(r, radius),
    );
}

fn fill_rect_rounded(scene: &mut Scene, r: Rect, radius: f32, color: Color) {
    if r.is_empty() {
        return;
    }
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        color.to_peniko(),
        None,
        &rounded(r, radius),
    );
}

/// Draws text that must not run out of the rectangle it belongs to.
///
/// A soundfont called `Orchestral Strings Ensemble Legato.sf2` in a 248-pixel
/// panel is the normal case, not the edge case, and text spilling over the
/// panel next to it is the difference between a tool and a mock-up.
fn draw_text_clipped(
    scene: &mut Scene,
    text: &TextLayout,
    clip: Rect,
    x: f32,
    y: f32,
    color: Color,
) {
    if clip.is_empty() || text.is_empty() {
        return;
    }
    // Both axes. Only the horizontal one was checked, which is why a row
    // clipped to a few pixels tall still drew its caption at full height, on
    // top of the row above it and down into the panel below.
    let needs_clip = x < clip.x
        || x + text.width > clip.right()
        || y < clip.y
        || y + text.height > clip.bottom();
    if needs_clip {
        scene.push_layer(
            Fill::NonZero,
            BlendMode::default(),
            1.0,
            Affine::IDENTITY,
            &KRect::new(
                clip.x as f64,
                clip.y as f64,
                clip.right() as f64,
                clip.bottom() as f64,
            ),
        );
    }
    draw_text(scene, text, x, y, color);
    if needs_clip {
        scene.pop_layer();
    }
}

fn fill_rect(scene: &mut Scene, r: Rect, color: Color) {
    if r.is_empty() {
        return;
    }
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        color.to_peniko(),
        None,
        &KRect::new(r.x as f64, r.y as f64, r.right() as f64, r.bottom() as f64),
    );
}

/// One note with a path, drawn as a single ribbon a row thick: along the
/// top of its line from start to end, then back along the bottom. One
/// outline rather than a shape per segment, so a see-through note colour
/// does not show a seam at every point.
///
/// The handles — a dot at each point — are drawn on every path note, small,
/// so where a slide begins and lands can be read at a glance; a selected
/// note's are larger and ringed, since those are the ones a drag will catch.
fn draw_note_path(
    scene: &mut Scene,
    v: &RollView,
    grid: Rect,
    note: &fontelle_model::Note,
    fill: Color,
    selected: bool,
    p: &crate::theme::Palette,
) {
    let half = (v.key_height.round().max(1.0) - 1.0) / 2.0;
    let line = crate::canvas::path_line(v, grid, note);
    let mut ribbon = BezPath::new();
    for (i, &(x, y)) in line.iter().enumerate() {
        let top = Point::new(x as f64, (y - half) as f64);
        if i == 0 {
            ribbon.move_to(top);
        } else {
            ribbon.line_to(top);
        }
    }
    for &(x, y) in line.iter().rev() {
        ribbon.line_to(Point::new(x as f64, (y + half) as f64));
    }
    ribbon.close_path();

    let clip = KRect::new(
        grid.x as f64,
        grid.y as f64,
        grid.right() as f64,
        grid.bottom() as f64,
    );
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &clip,
    );
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        fill.to_peniko(),
        None,
        &ribbon,
    );
    let radius = if selected { 3.5 } else { 2.0 };
    for (_, x, y) in crate::canvas::path_handles(v, grid, note) {
        let dot = vello::kurbo::Circle::new((x as f64, y as f64), radius);
        scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            p.text.to_peniko(),
            None,
            &dot,
        );
        if selected {
            scene.stroke(
                &Stroke::new(1.0),
                Affine::IDENTITY,
                p.accent.to_peniko(),
                None,
                &dot,
            );
        }
    }
    scene.pop_layer();
}

fn rounded(r: Rect, radius: f32) -> RoundedRect {
    // A radius bigger than half the shorter side is not a rounder rectangle,
    // it is an undefined path.
    let radius = radius.min(r.width / 2.0).min(r.height / 2.0).max(0.0);
    RoundedRect::new(
        r.x as f64,
        r.y as f64,
        r.right() as f64,
        r.bottom() as f64,
        radius as f64,
    )
}

/// The size and colour space every target here agrees on.
const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

#[derive(Debug)]
pub enum RenderError {
    /// No GPU we can use. On a developer's machine this is a problem; in a
    /// container it is a reason to skip, which is why it is a value and not a
    /// panic.
    NoAdapter(String),
    Device(String),
    Render(String),
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoAdapter(why) => write!(f, "no usable GPU adapter: {why}"),
            Self::Device(why) => write!(f, "the GPU device could not be opened: {why}"),
            Self::Render(why) => write!(f, "the frame could not be rendered: {why}"),
        }
    }
}

impl std::error::Error for RenderError {}

/// Renders scenes into memory, with no window and no surface.
///
/// This is to the window what `fontelle_app::render_offline` is to the audio
/// device: the same pipeline, driven without hardware attached, so the result
/// can be asserted on. It is the answer to the plan's §2.5 problem for the one
/// part of a GUI that genuinely is pixels.
pub struct Headless {
    context: RenderContext,
    dev_id: usize,
    renderer: Renderer,
    /// A theme's moving backdrops, drawn as the window draws them, so the
    /// dump stays the way to look at a theme. Made on first use.
    backdrops: Option<crate::backdrop::BackdropRenderer>,
}

impl Headless {
    pub fn new() -> Result<Self, RenderError> {
        // vello's own `RenderContext` rather than a hand-built instance: it
        // owns the wgpu version this crate is pinned to, and picking an adapter
        // is exactly the part worth not reimplementing.
        let mut context = RenderContext::new();
        let dev_id = block_on(context.device(None)).ok_or_else(|| {
            RenderError::NoAdapter("no adapter matched the default options".to_string())
        })?;

        let renderer = Renderer::new(
            &context.devices[dev_id].device,
            RendererOptions {
                use_cpu: false,
                antialiasing_support: vello::AaSupport::area_only(),
                num_init_threads: None,
                pipeline_cache: None,
            },
        )
        .map_err(|e| RenderError::Render(e.to_string()))?;

        Ok(Self {
            context,
            dev_id,
            renderer,
            backdrops: None,
        })
    }

    /// Draws `theme`'s shader pictures for a `width` × `height` pixel frame
    /// at `ppp` pixels per point — what the window does before each frame
    /// ([`crate::backdrop::BackdropRenderer::prepare`]). Read them back with
    /// [`shader_frames`](Self::shader_frames) and hand them to the scene.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_backdrops(
        &mut self,
        theme: &Theme,
        uses: &[(crate::theme::BackdropPanel, Rect)],
        width: u32,
        height: u32,
        ppp: f32,
        scale: f32,
        frame: &crate::backdrop::BackdropFrame,
    ) -> crate::backdrop::BackdropReport {
        let device = &self.context.devices[self.dev_id].device;
        let queue = &self.context.devices[self.dev_id].queue;
        let backdrops = self
            .backdrops
            .get_or_insert_with(|| crate::backdrop::BackdropRenderer::new(device, queue));
        backdrops.prepare(
            device,
            queue,
            &mut self.renderer,
            theme,
            uses,
            [width, height],
            ppp,
            scale,
            frame,
        )
    }

    /// The shader pictures [`prepare_backdrops`](Self::prepare_backdrops)
    /// made.
    pub fn shader_frames(&self) -> ShaderFrames {
        self.backdrops
            .as_ref()
            .map(|b| b.frames().clone())
            .unwrap_or_default()
    }

    /// Renders `scene` and returns tightly packed RGBA8, row-major from the
    /// top-left.
    pub fn render(
        &mut self,
        scene: &Scene,
        width: u32,
        height: u32,
        base: Color,
    ) -> Result<Vec<u8>, RenderError> {
        let device = &self.context.devices[self.dev_id].device;
        let queue = &self.context.devices[self.dev_id].queue;

        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fontelle-ui headless target"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TARGET_FORMAT,
            usage: wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());

        self.renderer
            .render_to_texture(
                device,
                queue,
                scene,
                &view,
                &RenderParams {
                    base_color: base.to_peniko(),
                    width,
                    height,
                    antialiasing_method: AaConfig::Area,
                },
            )
            .map_err(|e| RenderError::Render(e.to_string()))?;

        // Copies out of a texture want rows aligned to 256 bytes, so the
        // staging buffer is padded and the padding is dropped on the way out.
        let unpadded = width as usize * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
        let padded = unpadded.div_ceil(align) * align;

        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fontelle-ui headless readback"),
            size: (padded * height as usize) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("fontelle-ui headless copy"),
        });
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded as u32),
                    rows_per_image: None,
                },
            },
            size,
        );
        queue.submit([encoder.finish()]);

        let slice = staging.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| RenderError::Render(e.to_string()))?;

        let mapped = slice.get_mapped_range();
        let mut pixels = Vec::with_capacity(unpadded * height as usize);
        for row in 0..height as usize {
            pixels.extend_from_slice(&mapped[row * padded..row * padded + unpadded]);
        }
        drop(mapped);
        staging.unmap();

        Ok(pixels)
    }
}

/// Runs a future to completion on this thread.
///
/// `wgpu`'s setup calls are the only futures this crate has, and they resolve
/// on the first poll on native targets. A parking waker rather than a spin so
/// this is correct even where they do not, and hand-rolled rather than adding
/// an async runtime for three call sites — the same trade `fontelle_model`'s
/// hand-rolled date formatting makes.
pub(crate) fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};

    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    // Safe: `future` lives on this stack frame for the whole loop and is never
    // moved after the first poll.
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::park(),
        }
    }
}

/// Flopsynth's window (`docs/flopsynth-plan.md` §8).
pub struct FlopsynthChrome<'a> {
    pub layout: crate::canvas::FlopsynthLayout,
    pub view: &'a crate::canvas::FlopsynthView,
    /// Which control the pointer is over, as `(card, param)`.
    pub hover: Option<(usize, usize)>,
    /// Which control is being dragged.
    pub active: Option<(usize, usize)>,
    /// The routes to each control something modulates: `(card, param)` to
    /// its rings, oldest first — one band each, in its source's ink (§3.3).
    pub modulated: Vec<((usize, usize), Vec<crate::document::ModRing>)>,
    /// Where every source is now, one per `StudioHost::mod_sources` — the
    /// live dot on each band.
    pub source_values: Vec<f32>,
    /// A source badge being carried: which source, and where the pointer is.
    /// While one is in flight every control that could take it is lit.
    pub assigning: Option<(usize, (f32, f32))>,
    /// An effect card carried by its header (§8.5): the card, and the card
    /// it would land on if let go now — whose header is lit to say so.
    pub carrying_slot: Option<(usize, Option<usize>)>,
    /// A matrix row carried by its grip (§3.4): the row, and where it would
    /// land — a rule drawn there.
    pub carrying_route: Option<(usize, Option<usize>)>,
    /// Which controls could take it — the same list, worked out once by the
    /// host rather than asked per knob while a drag is running.
    pub destinations: Vec<(usize, usize)>,
    /// The Presets page's About column, line by line (`canvas::preset_about`).
    pub about: Vec<String>,
    /// The bank row the channel's preset is, outlined in the list; the
    /// selected row (`browse.selected`) is washed, and the two can differ.
    pub loaded: Option<usize>,
    /// The thumbnail under the About column's name (§5.2): the selected
    /// row's, else the loaded preset's; `None` until rendered.
    pub thumbnail: Option<crate::canvas::PresetThumbnail>,
    /// Where the pointer is, for the rows of the Presets page that light up
    /// under it — the shelves and the presets, which the hit test already
    /// names and the renderer only has to ask about.
    pub hover_at: (f32, f32),
    /// The tip due for what the pointer is on (§3.3), and its box —
    /// `canvas::flopsynth_tip`, after the studio's dwell.
    pub tooltip: Option<(String, crate::layout::Rect)>,
    /// Whether the Presets search box has the keyboard, so it can be drawn
    /// with the lit outline and a caret the way a focused field is.
    pub searching: bool,
    /// The box as a field while it has the keyboard (see
    /// [`BrowserChrome::search_field`]).
    pub search_field: Option<TextFieldChrome>,
    /// This frame of the sky through the canopy — see [`SkyFrame`]. `None`
    /// draws a still one.
    pub sky: Option<&'a SkyFrame>,
    /// Textures dropped into the skin folder (`skin.rs`); every surface is
    /// procedural without them.
    pub skin: Option<&'a crate::skin::Skin>,
    /// Motion (`motion.rs`, §3.1 principle 13): the arcs on their way, as
    /// `(card, param)` to the value to draw the arc at; how far the page
    /// has faded in; how far the value bubble has risen. All 1 when still.
    pub arc_values: Vec<((usize, usize), f32)>,
    pub page_alpha: f32,
    pub bubble_alpha: f32,
}

/// What the Presets page's search box says.
///
/// A function rather than a `format!` at the call site, for
/// [`voice_count_label`]'s reason: the window shapes its text ahead of
/// drawing it and the two have to ask for the same string.
pub fn search_caption(query: &str) -> String {
    if query.is_empty() {
        PRESET_SEARCH_HINT.to_string()
    } else {
        format!("{query}{}", crate::canvas::NAME_CARET)
    }
}

/// The search box while it has the keyboard: always the caret, even on an empty
/// query, so a focused-but-empty box is not drawn as the dead hint the way an
/// unfocused one is.
pub fn focused_search_caption(query: &str) -> String {
    format!("{query}{}", crate::canvas::NAME_CARET)
}

/// The search box with nothing typed in it.
pub const PRESET_SEARCH_HINT: &str = "Search presets \u{2014} type to filter";
/// What the list says when the search leaves nothing.
pub const NO_PRESETS_MATCH: &str = "nothing matches";
/// The tag on a row that is the user's own preset.
pub const MINE_TAG: &str = "mine";

/// A polyline, clipped to the rectangle it belongs in.
///
/// Clipped rather than trusted: a curve is computed from numbers a person is
/// dragging, and one that ran outside its own card would draw over the card
/// next to it.
fn stroke_polyline(
    scene: &mut Scene,
    points: &[(f32, f32)],
    clip: Rect,
    width: f32,
    colour: crate::theme::Color,
) {
    if points.len() < 2 || clip.is_empty() {
        return;
    }
    let mut path = BezPath::new();
    path.move_to(Point::new(points[0].0 as f64, points[0].1 as f64));
    for (x, y) in &points[1..] {
        path.line_to(Point::new(*x as f64, *y as f64));
    }
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            clip.x as f64,
            clip.y as f64,
            clip.right() as f64,
            clip.bottom() as f64,
        ),
    );
    scene.stroke(
        &Stroke::new(width as f64),
        Affine::IDENTITY,
        colour.to_peniko(),
        None,
        &path,
    );
    scene.pop_layer();
}

/// A polyline with a glow under it: the same line twice, wide and faint and
/// then thin and bright, which is what makes a curve read as *lit* rather
/// than drawn.
fn glow_polyline(scene: &mut Scene, points: &[(f32, f32)], clip: Rect, colour: Color) {
    stroke_polyline(scene, points, clip, 5.0, colour.with_alpha(0x38));
    stroke_polyline(scene, points, clip, 1.5, lighten(colour, 0.25));
}

/// The area under a polyline, down to the bottom of `clip`.
fn fill_under_polyline(scene: &mut Scene, points: &[(f32, f32)], clip: Rect, colour: Color) {
    if points.len() < 2 || clip.is_empty() {
        return;
    }
    let mut path = BezPath::new();
    path.move_to(Point::new(points[0].0 as f64, clip.bottom() as f64));
    for (x, y) in points {
        path.line_to(Point::new(*x as f64, *y as f64));
    }
    path.line_to(Point::new(
        points[points.len() - 1].0 as f64,
        clip.bottom() as f64,
    ));
    path.close_path();
    scene.push_layer(
        Fill::NonZero,
        BlendMode::default(),
        1.0,
        Affine::IDENTITY,
        &KRect::new(
            clip.x as f64,
            clip.y as f64,
            clip.right() as f64,
            clip.bottom() as f64,
        ),
    );
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        colour.to_peniko(),
        None,
        &path,
    );
    scene.pop_layer();
}

/// One colour part of the way to another.
fn mix(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color([
        mix(a.0[0], b.0[0]),
        mix(a.0[1], b.0[1]),
        mix(a.0[2], b.0[2]),
        mix(a.0[3], b.0[3]),
    ])
}

/// A rounded rectangle filled top to bottom from one colour to another.
fn fill_rect_vertical(scene: &mut Scene, r: Rect, radius: f32, top: Color, bottom: Color) {
    use vello::peniko::{Brush, Gradient};
    if r.is_empty() {
        return;
    }
    let gradient = Gradient::new_linear(
        Point::new(r.x as f64, r.y as f64),
        Point::new(r.x as f64, r.bottom() as f64),
    )
    .with_stops([(0.0, top.to_peniko()), (1.0, bottom.to_peniko())]);
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        &Brush::Gradient(gradient),
        None,
        &rounded(r, radius),
    );
}

/// A soft disc of colour fading to nothing at its edge — what a nebula is
/// made of, and the halo round a lit knob.
fn fill_glow(scene: &mut Scene, centre: (f32, f32), radius: f32, colour: Color, alpha: u8) {
    use vello::peniko::{Brush, Gradient};
    if radius <= 0.0 {
        return;
    }
    let gradient = Gradient::new_radial(Point::new(centre.0 as f64, centre.1 as f64), radius)
        .with_stops([
            (0.0, colour.with_alpha(alpha).to_peniko()),
            (1.0, colour.with_alpha(0).to_peniko()),
        ]);
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        &Brush::Gradient(gradient),
        None,
        &vello::kurbo::Circle::new((centre.0 as f64, centre.1 as f64), radius as f64),
    );
}

/// One card's picture.
///
/// Every one is drawn from numbers the *voice* reads — the oscillator's
/// current frame, the filter's own response, the envelope's own stages — for
/// the reason §8.1 rule 5 gives: a picture that lies is believed.
fn draw_flopsynth_picture(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    rect: Rect,
    picture: &crate::canvas::FlopsynthPicture,
    ink: Color,
    t: BridgeType,
) {
    use crate::canvas::{
        FlopsynthPicture, env_curve_points, response_curve_points, wave_curve_points,
    };
    let p = &theme.palette;
    if rect.is_empty() {
        return;
    }
    // The screen the picture is shown on: an inset display with a faint
    // raster (`bridge::draw_screen`) and a grid behind the curve, so it reads
    // as a scope rather than as another control.
    bridge::draw_screen(scene, theme, rect, ink);
    let inner = rect.inset(2.0);
    if inner.is_empty() {
        return;
    }
    let grid = p.border.with_alpha(0x60);
    for step in 1..4 {
        let x = inner.x + inner.width * step as f32 / 4.0;
        fill_rect(scene, Rect::new(x, inner.y, 1.0, inner.height), grid);
    }
    for step in [0.25, 0.75] {
        let y = inner.y + inner.height * step;
        fill_rect(scene, Rect::new(inner.x, y, inner.width, 1.0), grid);
    }

    match picture {
        FlopsynthPicture::None => {}
        FlopsynthPicture::Wave { points, position } => {
            // The zero line, so a wave's asymmetry is visible rather than
            // merely present.
            fill_rect(
                scene,
                Rect::new(inner.x, inner.y + inner.height * 0.5, inner.width, 1.0),
                p.border,
            );
            glow_polyline(scene, &wave_curve_points(inner, points), inner, p.accent);
            // Where the position knob sits across the table's frames, so the
            // picture says *which* frame it is showing.
            let x = inner.x + inner.width * position.clamp(0.0, 1.0);
            fill_rect(
                scene,
                Rect::new(x - 0.5, inner.y, 1.0, inner.height),
                p.playhead,
            );
        }
        // The editor's pencil (§4.3): the frame as a line in the source's
        // ink over a faint grid — quarters across, the zero line — so a
        // drawn point has something to be placed against.
        FlopsynthPicture::Draw { points, .. } => {
            for quarter in 1..4 {
                let x = inner.x + inner.width * quarter as f32 / 4.0;
                fill_rect(
                    scene,
                    Rect::new(x - 0.5, inner.y, 1.0, inner.height),
                    p.border,
                );
            }
            fill_rect(
                scene,
                Rect::new(inner.x, inner.y + inner.height * 0.5, inner.width, 1.0),
                p.border,
            );
            glow_polyline(scene, &wave_curve_points(inner, points), inner, ink);
        }
        // The editor's bars (§4.3): sixty-four partials up from the floor.
        FlopsynthPicture::Bars { amps, .. } => {
            fill_rect(
                scene,
                Rect::new(inner.x, inner.bottom() - 1.0, inner.width, 1.0),
                p.border,
            );
            for bar in crate::canvas::harmonic_bars(inner, amps) {
                fill_rect_rounded(scene, bar, 1.0, ink);
            }
        }
        FlopsynthPicture::Response {
            points,
            cutoff,
            resonance,
        } => {
            // Unity, so "this filter is doing nothing here" is readable.
            let unity = crate::canvas::RESPONSE_TOP_DB
                / (crate::canvas::RESPONSE_TOP_DB - crate::canvas::RESPONSE_BOTTOM_DB);
            fill_rect(
                scene,
                Rect::new(
                    inner.x,
                    inner.bottom() - inner.height * (1.0 - unity),
                    inner.width,
                    1.0,
                ),
                p.border,
            );
            let curve = response_curve_points(inner, points);
            fill_under_polyline(scene, &curve, inner, p.accent.with_alpha(0x2a));
            glow_polyline(scene, &curve, inner, p.accent);
            // The handle: where a drag on this picture is holding.
            let x = inner.x + inner.width * cutoff.clamp(0.0, 1.0);
            let y = inner.bottom() - inner.height * resonance.clamp(0.0, 1.0);
            fill_rect_rounded(
                scene,
                Rect::new(x - 3.0, y - 3.0, 6.0, 6.0),
                3.0,
                p.playhead,
            );
        }
        FlopsynthPicture::Envelope(pic) => {
            use crate::canvas::{EnvNode, env_loop_span, env_node_position};
            // The loop, shaded under the shape: the span of the stages it
            // names, with a rule at each end.
            if let Some((from, to)) = env_loop_span(inner, pic)
                && to > from
            {
                fill_rect(
                    scene,
                    Rect::new(from, inner.y, to - from, inner.height),
                    ink.with_alpha(0x22),
                );
                for x in [from, to] {
                    fill_rect(
                        scene,
                        Rect::new(x - 0.5, inner.y, 1.0, inner.height),
                        ink.with_alpha(0xa0),
                    );
                }
            }
            // In the card's ink — the envelope family's (§3.3), the same
            // its badge and its rings wear.
            let points = env_curve_points(inner, pic);
            fill_under_polyline(scene, &points, inner, ink.with_alpha(0x2a));
            glow_polyline(scene, &points, inner, ink);
            // A node at each corner, so the shape reads as its stages rather
            // than as one line; a hollow one at the middle of each shaped
            // stage, which is the bend's handle (§3.4).
            for node in [
                EnvNode::Attack,
                EnvNode::Hold,
                EnvNode::Decay,
                EnvNode::Sustain,
                EnvNode::Release,
            ] {
                if let Some((x, y)) = env_node_position(inner, pic, node) {
                    fill_rect_rounded(
                        scene,
                        Rect::new(x - 2.0, y - 2.0, 4.0, 4.0),
                        2.0,
                        p.playhead,
                    );
                }
            }
            for node in [
                EnvNode::AttackBend,
                EnvNode::DecayBend,
                EnvNode::ReleaseBend,
            ] {
                if let Some((x, y)) = env_node_position(inner, pic, node) {
                    stroke_rect_rounded(
                        scene,
                        Rect::new(x - 3.0, y - 3.0, 6.0, 6.0),
                        3.0,
                        1.2,
                        p.playhead,
                    );
                }
            }
        }
        FlopsynthPicture::Curve {
            points,
            marks,
            midline,
        } => {
            if *midline {
                fill_rect(
                    scene,
                    Rect::new(inner.x, inner.y + inner.height * 0.5, inner.width, 1.0),
                    p.border,
                );
            }
            if !points.is_empty() {
                let curve: Vec<(f32, f32)> = points
                    .iter()
                    .enumerate()
                    .map(|(i, v)| {
                        (
                            inner.x + inner.width * i as f32 / (points.len() - 1).max(1) as f32,
                            inner.bottom() - inner.height * v.clamp(0.0, 1.0),
                        )
                    })
                    .collect();
                fill_under_polyline(scene, &curve, inner, ink.with_alpha(0x22));
                glow_polyline(scene, &curve, inner, ink);
                for (x, h) in marks {
                    let px = inner.x + inner.width * x.clamp(0.0, 1.0);
                    let py = inner.bottom() - inner.height * h.clamp(0.0, 1.0);
                    fill_rect_rounded(
                        scene,
                        Rect::new(px - 3.0, py - 3.0, 6.0, 6.0),
                        3.0,
                        p.playhead,
                    );
                }
            } else {
                // Bars: a delay's taps, later and quieter.
                for (x, h) in marks {
                    let px = inner.x + inner.width * x.clamp(0.0, 1.0);
                    let bar_h = inner.height * h.clamp(0.0, 1.0);
                    fill_rect_rounded(
                        scene,
                        Rect::new(px - 2.0, inner.bottom() - bar_h, 4.0, bar_h),
                        2.0,
                        ink,
                    );
                }
            }
        }
        FlopsynthPicture::LfoShape { shape, phase } => {
            use crate::canvas::{lfo_shape_curve_points, lfo_shape_point_at};
            // The grid the points snap to, faint, and the middle line.
            if shape.grid > 1 {
                for i in 1..shape.grid {
                    let x = inner.x + inner.width * i as f32 / shape.grid as f32;
                    fill_rect(
                        scene,
                        Rect::new(x - 0.5, inner.y, 1.0, inner.height),
                        p.border.with_alpha(0x60),
                    );
                }
            }
            fill_rect(
                scene,
                Rect::new(inner.x, inner.y + inner.height * 0.5, inner.width, 1.0),
                p.border,
            );
            let curve = lfo_shape_curve_points(inner, shape);
            fill_under_polyline(scene, &curve, inner, ink.with_alpha(0x1c));
            glow_polyline(scene, &curve, inner, ink);
            // The points as handles; the tension handle at each segment's
            // middle, hollow, on the curve.
            for (index, point) in shape.points.iter().enumerate() {
                let (x, y) = lfo_shape_point_at(inner, point);
                fill_rect_rounded(
                    scene,
                    Rect::new(x - 3.0, y - 3.0, 6.0, 6.0),
                    3.0,
                    p.playhead,
                );
                let next = shape.points.get(index + 1);
                let next_x = next.map_or(1.0, |n| n.x);
                if next_x - point.x > 0.04 {
                    let mid = (point.x + next_x) / 2.0;
                    let mx = inner.x + inner.width * mid;
                    let my =
                        inner.y + inner.height * (0.5 - shape.value(mid).clamp(-1.0, 1.0) * 0.5);
                    stroke_rect_rounded(
                        scene,
                        Rect::new(mx - 2.5, my - 2.5, 5.0, 5.0),
                        2.5,
                        1.0,
                        p.playhead.with_alpha(0xb0),
                    );
                }
            }
            if !curve.is_empty() {
                let at = (phase.clamp(0.0, 1.0) * (curve.len() - 1) as f32).round() as usize;
                let (x, y) = curve[at.min(curve.len() - 1)];
                fill_rect_rounded(
                    scene,
                    Rect::new(x - 2.5, y - 2.5, 5.0, 5.0),
                    2.5,
                    lighten(ink, 0.5),
                );
            }
        }
        FlopsynthPicture::Sound {
            peaks,
            start,
            loop_region,
            name,
        } => {
            fill_rect(
                scene,
                Rect::new(inner.x, inner.y + inner.height * 0.5, inner.width, 1.0),
                p.border,
            );
            // The loop, shaded, under the shape.
            if let Some((from, to)) = loop_region {
                let x0 = inner.x + inner.width * from.clamp(0.0, 1.0);
                let x1 = inner.x + inner.width * to.clamp(0.0, 1.0);
                if x1 > x0 {
                    fill_rect(
                        scene,
                        Rect::new(x0, inner.y, x1 - x0, inner.height),
                        ink.with_alpha(0x28),
                    );
                    for x in [x0, x1] {
                        fill_rect(
                            scene,
                            Rect::new(x - 0.5, inner.y, 1.0, inner.height),
                            ink.with_alpha(0xa0),
                        );
                    }
                }
            }
            // The recording's shape: one column per peak pair, filled, the
            // way the arrangement draws a clip.
            if !peaks.is_empty() {
                let (top, bottom) = crate::canvas::sound_outline_points(inner, peaks);
                let mut path = BezPath::new();
                path.move_to(Point::new(top[0].0 as f64, top[0].1 as f64));
                for (x, y) in &top[1..] {
                    path.line_to(Point::new(*x as f64, *y as f64));
                }
                for (x, y) in bottom.iter().rev() {
                    path.line_to(Point::new(*x as f64, *y as f64));
                }
                path.close_path();
                scene.fill(
                    Fill::NonZero,
                    Affine::IDENTITY,
                    p.accent.with_alpha(0x70).to_peniko(),
                    None,
                    &path,
                );
                stroke_polyline(scene, &top, inner, 1.0, lighten(p.accent, 0.2));
                stroke_polyline(scene, &bottom, inner, 1.0, lighten(p.accent, 0.2));
                // Where the note starts.
                let x = inner.x + inner.width * start.clamp(0.0, 1.0);
                fill_rect(
                    scene,
                    Rect::new(x - 0.5, inner.y, 1.0, inner.height),
                    p.playhead,
                );
            }
            // Its name — or, with nothing dropped yet, what to do.
            if let Some(label) = labels.get_styled(name, t.value) {
                draw_text_clipped(
                    scene,
                    label,
                    inner,
                    inner.x + 4.0,
                    inner.y + 2.0,
                    if peaks.is_empty() {
                        p.text_muted
                    } else {
                        p.text
                    },
                );
            }
        }
        FlopsynthPicture::Partials { bars, harmonics } => {
            // The harmonic grid: where a *table's* partials would be. What
            // the bars stand sharp of.
            let grid_ink = p.border.with_alpha(0x90);
            for h in 1..=*harmonics {
                let x = inner.x + inner.width * h as f32 / (*harmonics as f32 + 0.5);
                fill_rect(
                    scene,
                    Rect::new(x - 0.5, inner.y, 1.0, inner.height),
                    grid_ink,
                );
            }
            for (at, height) in bars {
                let x = inner.x + inner.width * at / (*harmonics as f32 + 0.5);
                if x < inner.x || x > inner.right() {
                    continue;
                }
                let h = inner.height * height.clamp(0.0, 1.0);
                fill_glow(scene, (x, inner.bottom() - h), 4.0, p.accent, 0x60);
                fill_rect(
                    scene,
                    Rect::new(x - 1.0, inner.bottom() - h, 2.0, h),
                    lighten(p.accent, 0.2),
                );
            }
        }
        FlopsynthPicture::Steps {
            steps,
            length,
            playhead,
            ..
        } => {
            use crate::canvas::step_bars;
            fill_rect(
                scene,
                Rect::new(inner.x, inner.y + inner.height * 0.5, inner.width, 1.0),
                p.border,
            );
            for (index, bar) in step_bars(inner, steps, *length).iter().enumerate() {
                // The step the newest voice is on is lit; the rest wear the
                // source's ink.
                let colour = if *playhead == Some(index) {
                    p.playhead
                } else {
                    ink
                };
                fill_rect_rounded(scene, *bar, 2.0, colour);
            }
        }
        FlopsynthPicture::Lfo { points, phase } => {
            fill_rect(
                scene,
                Rect::new(inner.x, inner.y + inner.height * 0.5, inner.width, 1.0),
                p.border,
            );
            let curve = wave_curve_points(inner, points);
            glow_polyline(scene, &curve, inner, ink);
            // The dot: where the newest voice is in the cycle. The shape says
            // what the LFO is; this says what it is doing (§11, phase 6).
            //
            // Read off the drawn curve rather than computed a second way, so
            // it cannot sit off the line it is meant to be on — the same rule
            // the envelope's nodes follow.
            if !curve.is_empty() {
                let at = (phase.clamp(0.0, 1.0) * (curve.len() - 1) as f32).round() as usize;
                let (x, y) = curve[at.min(curve.len() - 1)];
                fill_rect_rounded(
                    scene,
                    Rect::new(x - 2.5, y - 2.5, 5.0, 5.0),
                    2.5,
                    p.playhead,
                );
            }
        }
    }
}

/// Flopsynth's window: cards laid out as the signal flows.
///
/// The drawing has almost nothing to decide — every rectangle and every
/// polyline comes from `canvas/flopsynth.rs`, which is pure and tested (§8.1
/// rule 10). What is left here is colour.
/// The page tabs, the badges and the matrix — everything on Flopsynth's window
/// that is not a card.
fn draw_flopsynth_chrome(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &FlopsynthChrome<'_>,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let l = &chrome.layout;

    // The tab strip: a head-up display floating on the sky, the page you
    // are on lit (`bridge::draw_hud_tab`).
    let t = bridge_type(chrome.view.scale);
    for (page, rect) in &l.tabs {
        bridge::draw_hud_tab(
            scene,
            theme,
            labels,
            *rect,
            page.label(),
            *page == chrome.view.page,
            t.heading,
        );
    }

    // How many voices are sounding, at the right-hand end of the tab strip.
    //
    // A read-out and not a control, so it is text rather than a box:
    // polyphony is a number somebody *sets*, and the only way to know whether
    // sixteen is enough for what they are playing is to watch this (§11,
    // phase 6). Off the audio thread's own state — see `VoiceMeter`.
    if let Some((_, first)) = l.tabs.first()
        && let Some(text) = labels.get_styled(&voice_count_label(chrome.view.voices), t.value)
    {
        let strip = Rect::new(l.body.x, first.y, l.body.width, first.height);
        draw_text_clipped(
            scene,
            text,
            strip,
            strip.right() - text.width - m.panel_padding,
            strip.y + (strip.height - text.height) / 2.0,
            match chrome.view.voices {
                0 => p.text_muted,
                _ => p.accent,
            },
        );
    }
    // The scale chooser (§3.2): a chip on the strip reading the scale, lit
    // under the pointer like a tab.
    if !l.scale_chip.is_empty() {
        let chip = l.scale_chip.inset(2.0);
        let lit = chip.contains(chrome.hover_at.0, chrome.hover_at.1);
        fill_rect_rounded(
            scene,
            chip,
            m.corner_radius,
            if lit { p.panel_header } else { p.panel },
        );
        stroke_rect_rounded(
            scene,
            chip,
            m.corner_radius,
            1.0,
            if lit { p.accent } else { p.border },
        );
        if let Some(text) = labels.get_styled(&scale_label(chrome.view.scale), t.value) {
            draw_text_clipped(
                scene,
                text,
                chip,
                chip.x + ((chip.width - text.width) / 2.0).max(1.0),
                chip.y + (chip.height - text.height) / 2.0,
                if lit { p.text } else { p.text_muted },
            );
        }
    }

    // The header's action chips (§3.2, §5), drawn like the scale chooser;
    // the A/B pair's playing slot is lit in the accent, so which of the two
    // is sounding can be read from across the room.
    for (chip, rect) in &l.header_chips {
        if rect.is_empty() {
            continue;
        }
        let chip_rect = rect.inset(2.0);
        let hovered = chip_rect.contains(chrome.hover_at.0, chrome.hover_at.1);
        let playing = match chip {
            crate::canvas::HeaderChip::SlotA => !chrome.view.on_b,
            crate::canvas::HeaderChip::SlotB => chrome.view.on_b,
            _ => false,
        };
        fill_rect_rounded(
            scene,
            chip_rect,
            m.corner_radius,
            if playing {
                p.accent.with_alpha(0x40)
            } else if hovered {
                p.panel_header
            } else {
                p.panel
            },
        );
        stroke_rect_rounded(
            scene,
            chip_rect,
            m.corner_radius,
            1.0,
            if playing || hovered {
                p.accent
            } else {
                p.border
            },
        );
        if let Some(text) = labels.get_styled(chip.label(), t.value) {
            draw_text_clipped(
                scene,
                text,
                chip_rect,
                chip_rect.x + ((chip_rect.width - text.width) / 2.0).max(1.0),
                chip_rect.y + (chip_rect.height - text.height) / 2.0,
                if playing || hovered {
                    p.text
                } else {
                    p.text_muted
                },
            );
        }
    }

    // The mod strip (§3.4): a band set into the hull under every page,
    // with a badge per source on it. Each badge wears its family's ink —
    // the ink its rings are drawn in, so a ring on a knob and the badge it
    // came from read as one thing (§8.1 rule 6) — with the source's own
    // picture on it and a hairline along its foot reading where the source
    // is now.
    if !l.strip.is_empty() {
        fill_rect_rounded(scene, l.strip, m.corner_radius, p.window.with_alpha(0xa0));
        stroke_rect_rounded(
            scene,
            l.strip,
            m.corner_radius,
            1.0,
            p.border.with_alpha(0x80),
        );
    }
    for (index, rect) in l.badges.iter().enumerate() {
        let Some(name) = chrome.view.sources.get(index) else {
            continue;
        };
        if rect.is_empty() {
            continue;
        }
        let ink = chrome
            .view
            .source_families
            .get(index)
            .map_or(p.modulation, |family| family_ink(*family, p));
        let carried = chrome.assigning.map(|(which, _)| which) == Some(index);
        let inspected = chrome.view.inspector == Some(index);
        let lit = rect.contains(chrome.hover_at.0, chrome.hover_at.1);
        let ground = if carried {
            ink
        } else if inspected {
            mix(p.panel, ink, 0.35)
        } else if lit {
            mix(p.panel, ink, 0.15)
        } else {
            p.panel
        };
        fill_rect_rounded(scene, *rect, m.corner_radius, ground);
        stroke_rect_rounded(
            scene,
            *rect,
            m.corner_radius,
            if inspected { 1.5 } else { 1.0 },
            if inspected || lit {
                lighten(ink, 0.2)
            } else {
                ink.with_alpha(0xa0)
            },
        );
        let anatomy = crate::canvas::badge_anatomy(*rect, chrome.view.scale);
        let measure = |s: &str| -> f32 {
            labels
                .get_styled(s, t.caption)
                .map_or(f32::MAX, |l| l.width)
        };
        let short = chrome
            .view
            .source_short
            .get(index)
            .map_or("", String::as_str);
        let caption = crate::canvas::badge_caption(name, short, anatomy.name.width, &measure);
        if let Some(text) = labels.get_styled(&caption, t.caption) {
            draw_text_clipped(
                scene,
                text,
                anatomy.name,
                anatomy.name.x + ((anatomy.name.width - text.width) / 2.0).max(0.0),
                anatomy.name.y + (anatomy.name.height - text.height) / 2.0,
                if carried { p.window } else { p.text },
            );
        }
        // The picture: the source's shape, in its ink; a source with none
        // (a velocity, the wheel) shows its level as a bar instead, so
        // every badge has something that moves.
        let shape = chrome
            .view
            .source_shapes
            .get(index)
            .map(|s| s.as_slice())
            .unwrap_or(&[]);
        let now = chrome.source_values.get(index).copied();
        let bipolar = chrome
            .view
            .source_families
            .get(index)
            .is_some_and(|family| family.bipolar());
        if shape.len() >= 2 {
            let points = crate::canvas::badge_points(anatomy.picture, shape);
            stroke_polyline(scene, &points, anatomy.picture, 1.2, ink);
        } else if !anatomy.picture.is_empty() {
            // One value — a macro's — or none: a bar from the floor (or the
            // middle, for a source that swings both ways) to where it is.
            let value = shape.first().copied().or(now).unwrap_or(0.0);
            let bar = level_bar(anatomy.picture, value, bipolar);
            fill_rect_rounded(scene, bar, 1.0, ink);
        }
        // The level hairline: where the source is now, from the left, or
        // from the middle for a bipolar one.
        if !anatomy.level.is_empty() {
            fill_rect_rounded(scene, anatomy.level, 1.0, p.border);
            if let Some(now) = now {
                let live = level_run(anatomy.level, now, bipolar);
                fill_rect_rounded(scene, live, 1.0, lighten(ink, 0.15));
            }
        }
    }

    // The table (`docs/flopsynth-next.md` §3.4).
    if !l.matrix.is_empty() {
        draw_flop_matrix(scene, theme, labels, chrome, t);
    }

    // The badge under the pointer while it is being carried, so a drag has
    // something in hand rather than only a cursor.
    if let Some((index, (x, y))) = chrome.assigning
        && let Some(name) = chrome.view.sources.get(index)
    {
        let rect = Rect::new(
            x + 8.0,
            y - crate::canvas::BADGE_H / 2.0,
            crate::canvas::BADGE_W,
            crate::canvas::BADGE_H,
        );
        fill_rect_rounded(scene, rect, m.corner_radius, p.modulation);
        if let Some(text) = labels.get(name) {
            draw_text_clipped(
                scene,
                text,
                rect,
                rect.x + 5.0,
                rect.y + (rect.height - text.height) / 2.0,
                p.window,
            );
        }
    }
}

/// The Matrix page's table (`docs/flopsynth-next.md` §3.4): a head over
/// each column — the source's and the destination's sort — and `+ route`
/// at the right; then a row per route, its grip, the source and destination
/// as chips (they are choosers), the depth slider with the source's live
/// dot on it, the via and the curve as chips, the invert and on/off pills,
/// and the ✕. A row being carried is dimmed, with a rule where it would
/// land.
fn draw_flop_matrix(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &FlopsynthChrome<'_>,
    t: BridgeType,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let l = &chrome.layout;
    let scale = chrome.view.scale;
    let hover = chrome.hover_at;
    fill_rect_rounded(scene, l.matrix, m.corner_radius, p.panel);
    stroke_rect_rounded(scene, l.matrix, m.corner_radius, 1.0, p.border);
    let header = Rect::new(
        l.matrix.x,
        l.matrix.y,
        l.matrix.width,
        (crate::canvas::CARD_HEADER * scale).min(l.matrix.height),
    );
    fill_rect(scene, header, p.panel_header);
    let head = &l.matrix_header;
    let heads = [
        head.source,
        head.destination,
        head.depth,
        head.via,
        head.curve,
        head.invert,
        head.bypass,
    ];
    for (rect, caption) in heads.iter().zip(crate::canvas::MATRIX_HEADS) {
        if rect.is_empty() {
            continue;
        }
        // The two that sort light under the pointer, like a tab.
        let sorts = *rect == head.source || *rect == head.destination;
        let lit = sorts && rect.contains(hover.0, hover.1);
        if let Some(text) = labels.get_styled(caption, t.caption) {
            draw_text_clipped(
                scene,
                text,
                *rect,
                rect.x + 4.0 * scale,
                rect.y + (rect.height - text.height) / 2.0,
                if lit { p.text } else { p.text_muted },
            );
        }
    }
    if !head.add.is_empty() {
        let lit = head.add.contains(hover.0, hover.1);
        fill_rect_rounded(
            scene,
            head.add,
            head.add.height / 2.0,
            if lit {
                p.accent.with_alpha(0x40)
            } else {
                p.panel
            },
        );
        stroke_rect_rounded(scene, head.add, head.add.height / 2.0, 1.0, p.accent);
        if let Some(text) = labels.get_styled(crate::canvas::ADD_ROUTE, t.value) {
            draw_text_clipped(
                scene,
                text,
                head.add,
                head.add.x + ((head.add.width - text.width) / 2.0).max(0.0),
                head.add.y + (head.add.height - text.height) / 2.0,
                if lit { p.text } else { p.accent },
            );
        }
    }
    if chrome.view.routes.is_empty()
        && let Some(text) = labels.get(NO_ROUTES)
    {
        let body = Rect::new(
            l.matrix.x,
            header.bottom(),
            l.matrix.width,
            (l.matrix.height - header.height).max(0.0),
        );
        draw_text_clipped(scene, text, body, body.x + 8.0, body.y + 6.0, p.text_muted);
    }
    let carried = chrome.carrying_route.map(|(row, _)| row);
    for (index, row) in l.routes.iter().enumerate() {
        let Some(route) = chrome.view.routes.get(index) else {
            continue;
        };
        if row.frame.is_empty() {
            continue;
        }
        let dim = carried == Some(index) || route.bypass;
        let ink = if dim { p.text_muted } else { p.text };
        // The grip: three dots down the left, brighter under the pointer.
        if !row.grip.is_empty() {
            let lit = row.grip.contains(hover.0, hover.1);
            let cx = row.grip.x + row.grip.width / 2.0;
            let cy = row.grip.y + row.grip.height / 2.0;
            for dy in [-4.0, 0.0, 4.0] {
                fill_rect_rounded(
                    scene,
                    Rect::new(cx - 1.0, cy + dy * scale - 1.0, 2.0, 2.0),
                    1.0,
                    if lit { p.text } else { p.text_muted },
                );
            }
        }
        let chip_of = |rect: Rect| {
            Rect::new(
                rect.x,
                rect.y + 2.0 * scale,
                rect.width,
                (rect.height - 4.0 * scale).max(0.0),
            )
        };
        for (rect, text) in [
            (row.source, route.source.as_str()),
            (row.destination, route.destination.as_str()),
            (
                row.via,
                route.via.as_deref().unwrap_or(crate::canvas::NO_VIA),
            ),
            (row.curve, route.curve.as_str()),
        ] {
            if rect.is_empty() {
                continue;
            }
            let lit = rect.contains(hover.0, hover.1);
            draw_flop_chip(
                scene,
                theme,
                labels,
                chip_of(rect),
                text,
                lit,
                Some(t.value),
            );
        }
        // The depth slider: a groove, a centre mark, and a bar growing
        // from the middle — bipolar, because a depth is — in the source's
        // ink, with the source's live value as a dot along it.
        if !row.depth.is_empty() {
            let source = chrome.view.sources.iter().position(|s| *s == route.source);
            let family_ink = source
                .and_then(|i| chrome.view.source_families.get(i))
                .map_or(p.modulation, |family| family_ink(*family, p));
            let bar_ink = if dim {
                family_ink.with_alpha(0x60)
            } else {
                family_ink
            };
            fill_rect_rounded(scene, row.depth, 2.0, p.window);
            let middle = row.depth.x + row.depth.width / 2.0;
            fill_rect(
                scene,
                Rect::new(middle - 0.5, row.depth.y, 1.0, row.depth.height),
                p.border,
            );
            let reach = row.depth.width / 2.0 * route.depth.clamp(-1.0, 1.0);
            let bar = Rect::new(
                middle.min(middle + reach),
                row.depth.y + 2.0,
                reach.abs(),
                (row.depth.height - 4.0).max(0.0),
            );
            fill_rect_rounded(scene, bar, 2.0, bar_ink);
            if let Some(now) = source.and_then(|i| chrome.source_values.get(i))
                && !route.bypass
            {
                let bipolar = source
                    .and_then(|i| chrome.view.source_families.get(i))
                    .is_some_and(|family| family.bipolar());
                // Where the route is *now*: the source's value along the
                // bar, from the middle, as far as the depth reaches.
                let at = if bipolar { *now } else { now.clamp(0.0, 1.0) };
                let x = middle + reach * at.clamp(-1.0, 1.0);
                let r = 2.5 * scale;
                scene.fill(
                    Fill::NonZero,
                    Affine::IDENTITY,
                    lighten(bar_ink, 0.4).to_peniko(),
                    None,
                    &vello::kurbo::Circle::new(
                        (x as f64, (row.depth.y + row.depth.height / 2.0) as f64),
                        r as f64,
                    ),
                );
            }
        }
        for (rect, on) in [(row.invert, route.invert), (row.bypass, !route.bypass)] {
            if rect.is_empty() {
                continue;
            }
            let lit = rect.contains(hover.0, hover.1);
            let pill = Rect::new(
                rect.x + (rect.width - 26.0 * scale) / 2.0,
                rect.y,
                26.0 * scale,
                rect.height,
            );
            draw_flop_switch(scene, theme, pill, pill.width + 12.0, on, lit);
        }
        if !row.remove.is_empty() {
            let lit = row.remove.contains(hover.0, hover.1);
            draw_icon(
                scene,
                crate::icon::Icon::Trash,
                row.remove.inset(3.0),
                if lit { p.meter_peak } else { ink },
            );
        }
        if carried == Some(index) {
            fill_rect_rounded(scene, row.frame, 2.0, p.window.with_alpha(0x90));
        }
    }
    // Where a carried row would land: a rule above the row it goes before,
    // or under the last.
    if let Some((_, Some(landing))) = chrome.carrying_route {
        let y = l
            .routes
            .get(landing)
            .filter(|row| !row.frame.is_empty())
            .map(|row| row.frame.y)
            .or_else(|| {
                l.routes
                    .iter()
                    .rev()
                    .find(|row| !row.frame.is_empty())
                    .map(|row| row.frame.bottom())
            });
        if let Some(y) = y {
            fill_rect(
                scene,
                Rect::new(l.matrix.x + 4.0, y - 1.0, l.matrix.width - 8.0, 2.0),
                p.accent,
            );
        }
    }
    // The thumb, when rows are hidden: the same mark the menus and the
    // preset list use for the same fact.
    if !l.matrix_scrollbar.is_empty() {
        fill_rect_rounded(scene, l.matrix_scrollbar, 2.0, p.text_muted);
    }
}

/// A vertical bar in `area` from its floor up to `value`, or from its
/// middle either way for a bipolar value — a badge's picture of a source
/// that is one number.
fn level_bar(area: Rect, value: f32, bipolar: bool) -> Rect {
    let w = (area.width * 0.4).clamp(4.0, 12.0);
    let x = area.x + (area.width - w) / 2.0;
    if bipolar {
        let middle = area.y + area.height / 2.0;
        let reach = area.height / 2.0 * value.clamp(-1.0, 1.0);
        Rect::new(x, (middle - reach).min(middle), w, reach.abs().max(1.0))
    } else {
        let h = area.height * value.clamp(0.0, 1.0);
        Rect::new(x, area.bottom() - h, w, h.max(1.0))
    }
}

/// A run along a hairline from its left end to `value`, or from its middle
/// either way for a bipolar value.
fn level_run(line: Rect, value: f32, bipolar: bool) -> Rect {
    if bipolar {
        let middle = line.x + line.width / 2.0;
        let reach = line.width / 2.0 * value.clamp(-1.0, 1.0);
        Rect::new(
            (middle + reach).min(middle),
            line.y,
            reach.abs().max(1.0),
            line.height,
        )
    } else {
        Rect::new(
            line.x,
            line.y,
            (line.width * value.clamp(0.0, 1.0)).max(1.0),
            line.height,
        )
    }
}

/// What the voice read-out says.
///
/// A function rather than a `format!` at the call site, because the window
/// shapes its text ahead of drawing it and the two have to ask for the same
/// string — a caption shaped under one spelling and drawn under another is a
/// blank space.
pub fn voice_count_label(voices: usize) -> String {
    match voices {
        0 => "silent".to_string(),
        1 => "1 voice".to_string(),
        n => format!("{n} voices"),
    }
}

/// The bridge's type scale (`docs/flopsynth-next.md` §3.1, principle 11)
/// at the window's scale: headings — card names, tabs — at 15 px Medium,
/// captions at 11 px Regular, values at 11 px Medium. Three sizes of
/// everything, and the same three at 75 % or 150 %. Eleven rather than
/// §3.1's twelve for the captions and values: they are capitals in a
/// 56-pixel cell, and "WARP AMT" is 61 pixels at twelve and 56 at eleven
/// (measured; the cell was 60 in the plan).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeType {
    pub heading: crate::text::TextStyle,
    pub caption: crate::text::TextStyle,
    pub value: crate::text::TextStyle,
}

pub const HEADING_PX: f32 = 15.0;
pub const CAPTION_PX: f32 = 11.0;
pub const VALUE_PX: f32 = 11.0;

pub fn bridge_type(scale: f32) -> BridgeType {
    use crate::text::{TextStyle, Weight};
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    BridgeType {
        heading: TextStyle::new(HEADING_PX * scale, Weight::MEDIUM),
        caption: TextStyle::new(CAPTION_PX * scale, Weight::NORMAL),
        value: TextStyle::new(VALUE_PX * scale, Weight::MEDIUM),
    }
}

/// What a knob's hover bubble reads: its caption and its value. A
/// function, for [`voice_count_label`]'s reason.
pub fn bubble_label(caption: &str, display: &str) -> String {
    format!("{caption}  {display}")
}

/// What the scale chooser reads: "100 %". A function, for
/// [`voice_count_label`]'s reason — shaped ahead and drawn under one
/// spelling.
pub fn scale_label(scale: f32) -> String {
    format!("{} %", (scale * 100.0).round() as i32)
}

/// The matrix panel's heading, and what it says when it is empty.
pub const NO_ROUTES: &str = "no routes \u{2014} drag a source onto a knob";

/// The arc round a control something modulates (§8.1 rule 6).
///
/// **Outside the groove**, in the band `canvas::ring_hit` answers to, so what
/// is drawn and what can be grabbed are the same ring.
///
/// It follows the knob's own 270° sweep — seven o'clock round to five o'clock
/// — rather than a full circle, for two reasons. It reads as *this* knob's
/// arc, and it never reaches the top of the cell: a cell is sixty pixels tall
/// and the caption sits in its first fourteen, so a ring that went over the
/// top struck through the word naming the knob it belonged to. A bipolar depth
/// grows from straight up, which is the middle of that sweep.
/// The ink a source's family wears (§3.3; theme format v8).
pub fn family_ink(family: crate::document::SourceFamily, p: &crate::theme::Palette) -> Color {
    use crate::document::SourceFamily;
    match family {
        SourceFamily::Envelope => p.mod_envelope,
        SourceFamily::Lfo => p.mod_lfo,
        SourceFamily::Macro => p.mod_macro,
        SourceFamily::Note => p.mod_note,
        SourceFamily::Performance => p.mod_performance,
    }
}

/// A knob's modulation rings (§3.3): one band per route, stacked outward
/// from the groove, the oldest nearest — each an arc from straight up out
/// to its depth in its source's ink, with a dot at where the source is now
/// (`values`, per source) when it is moving. `lit` draws the whole sweep in
/// the matrix's ink while a badge is over the knob: "this one will take
/// it".
fn draw_modulation_rings(
    scene: &mut Scene,
    theme: &Theme,
    knob: Rect,
    value: f32,
    rings: &[crate::document::ModRing],
    values: &[f32],
    lit: bool,
) {
    use vello::kurbo::{BezPath, Circle, Stroke};

    if knob.is_empty() {
        return;
    }
    let p = &theme.palette;
    let (cx, cy) = (knob.x + knob.width / 2.0, knob.y + knob.height / 2.0);
    // `draw_knob`'s own angles, so the two are one control: `t` runs 0..1
    // over the sweep and `0.5` is straight up.
    let point = |radius: f32, t: f32| {
        let a = (-0.75 + 1.5 * t) * std::f32::consts::PI;
        (
            (cx + radius * a.sin()) as f64,
            (cy - radius * a.cos()) as f64,
        )
    };
    let arc = |radius: f32, from: f32, to: f32| {
        let mut path = BezPath::new();
        const STEPS: usize = 32;
        for step in 0..=STEPS {
            let t = from + (to - from) * step as f32 / STEPS as f32;
            let at = point(radius, t);
            if step == 0 {
                path.move_to(at);
            } else {
                path.line_to(at);
            }
        }
        path
    };

    let bands = crate::canvas::ring_bands(knob, rings.len());
    for (ring, band) in rings.iter().zip(bands.iter()) {
        let (inner, thick) = *band;
        let radius = inner + thick / 2.0;
        let ink = family_ink(ring.family, p);
        // The band's arc is the route's **range** (§3.3): from the knob's
        // own value out by the depth, one way for an envelope or a macro
        // and both for an LFO. The whole band faintly under it, so a route
        // at nothing is still a ring.
        scene.stroke(
            &Stroke::new(f64::from(thick.max(1.0))),
            vello::kurbo::Affine::IDENTITY,
            ink.with_alpha(0x30).to_peniko(),
            None,
            &arc(radius, 0.0, 1.0),
        );
        let (from, to) = crate::canvas::ring_range(value, ring.depth, ring.family.bipolar());
        // The band pulses in step with its source (§3.1 principle 13): a
        // little brighter and a little thicker as the source rises, so a
        // moving ring reads as moving before the dot is looked for.
        let pulse = values
            .get(ring.source)
            .map_or(0.0, |v| v.abs().clamp(0.0, 1.0));
        let band_ink = if pulse > 0.0 {
            lighten(ink, 0.35 * pulse)
        } else {
            ink
        };
        scene.stroke(
            &Stroke::new(f64::from(thick.max(1.0) + 0.8 * pulse)),
            vello::kurbo::Affine::IDENTITY,
            band_ink.to_peniko(),
            None,
            &arc(radius, from, to),
        );
        // The live dot: where the source is putting the knob now.
        if let Some(source) = values.get(ring.source)
            && source.abs() > 1e-3
        {
            let t = crate::canvas::ring_live(value, ring.depth, *source);
            let (x, y) = crate::canvas::ring_dot(knob, *band, t);
            scene.fill(
                vello::peniko::Fill::NonZero,
                vello::kurbo::Affine::IDENTITY,
                lighten(ink, 0.5).to_peniko(),
                None,
                &Circle::new((x as f64, y as f64), f64::from(thick.max(1.5)) * 0.9),
            );
        }
    }
    if lit {
        let (gap, band) = crate::canvas::ring_band(knob);
        let radius = knob.width / 2.0 + gap + rings.len() as f32 * (band + 1.0) + band / 2.0;
        scene.stroke(
            &Stroke::new(1.0),
            vello::kurbo::Affine::IDENTITY,
            p.modulation.to_peniko(),
            None,
            &arc(radius, 0.0, 1.0),
        );
    }
}

/// The hover bubble and the tip (§3.3), drawn after every console so
/// nothing paints over them. The bubble is the knob under the pointer — or
/// the one being turned — saying its caption and its value above itself,
/// opaque, never over the knob; a knob only, since a chip and a pill carry
/// their own value. The tip is drawn like the studio's: its own outline,
/// because it floats over whatever is under it.
fn draw_flopsynth_overlays(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &FlopsynthChrome<'_>,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let l = &chrome.layout;
    let t = bridge_type(chrome.view.scale);
    if let Some(which) = chrome.active.or(chrome.hover)
        && let Some(card) = chrome.view.cards.get(which.0)
        && let Some(param) = card.group.params.get(which.1)
        && matches!(param.kind, ParamKind::Knob)
        && let Some(cell) = l
            .cards
            .get(which.0)
            .and_then(|placed| placed.cells.iter().find(|(p, _)| *p == which.1))
            .map(|(_, cell)| *cell)
        && let Some(text) = labels.get_styled(&bubble_label(&param.label, &param.display), t.value)
    {
        let knob = crate::canvas::cell_anatomy(
            cell,
            card.size_of(which.1),
            &param.kind,
            chrome.view.scale,
        )
        .control;
        let bubble = crate::canvas::hover_bubble_rect(knob, (text.width, text.height), l.whole);
        if !bubble.is_empty() {
            // Rising: faded in, and lifted a few pixels into place.
            let rise = chrome.bubble_alpha.clamp(0.0, 1.0);
            let alpha = (rise * 255.0) as u8;
            let bubble = Rect::new(
                bubble.x,
                bubble.y + (1.0 - rise) * 4.0,
                bubble.width,
                bubble.height,
            );
            fill_rect_rounded(scene, bubble, m.corner_radius, p.border.with_alpha(alpha));
            fill_rect_rounded(
                scene,
                bubble.inset(1.0),
                m.corner_radius,
                p.panel_header.with_alpha(alpha),
            );
            draw_text_clipped(
                scene,
                text,
                bubble,
                bubble.x + (bubble.width - text.width) / 2.0,
                bubble.y + (bubble.height - text.height) / 2.0,
                p.text.with_alpha(alpha),
            );
        }
    }
    if let Some((caption, rect)) = &chrome.tooltip
        && !rect.is_empty()
        && let Some(text) = labels.get(caption)
    {
        fill_rect_rounded(scene, *rect, m.corner_radius, p.border);
        fill_rect_rounded(scene, rect.inset(1.0), m.corner_radius, p.panel_header);
        draw_text_clipped(
            scene,
            text,
            *rect,
            rect.x + crate::tooltip::TOOLTIP_PAD,
            rect.y + (rect.height - text.height) / 2.0,
            p.text,
        );
    }
}

fn draw_flopsynth(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &FlopsynthChrome<'_>) {
    let m = &theme.metrics;
    let l = &chrome.layout;
    if l.body.is_empty() {
        return;
    }

    // The bridge (`bridge.rs`): the hull first, the ground under everything,
    // then the canopy — the window onto the sky — with the page tabs floating
    // on it, then the consoles set into the hull. Nothing else in this
    // program draws a gradient, and this window is the one place the brief
    // asked for a *room* rather than a panel.
    let ground = Rect::new(
        l.whole.x - m.panel_margin,
        l.whole.y - m.panel_margin,
        l.whole.width + m.panel_margin * 2.0,
        l.whole.height + m.panel_margin * 2.0,
    );
    // The sky fills from the top of the window down to the canopy's foot:
    // the tab strip is drawn over it as a head-up display.
    let opening = Rect::new(
        ground.x + 2.0,
        ground.y + 2.0,
        ground.width - 4.0,
        (l.canopy.bottom() - ground.y - 2.0).max(0.0),
    );
    bridge::draw_hull(scene, theme, ground, opening.bottom() + 4.0, chrome.skin);
    bridge::draw_canopy(
        scene,
        theme,
        opening,
        l.canopy,
        chrome.view.scale,
        chrome.sky,
        chrome.skin,
    );
    draw_flopsynth_chrome(scene, theme, labels, chrome);
    // The page fades in (§3.1 principle 13): everything under the canopy
    // and above the strip drawn through a layer at the fade's alpha —
    // only while it fades, because a layer is a copy of the window.
    let fading = chrome.page_alpha < 0.999;
    if fading {
        scene.push_layer(
            Fill::NonZero,
            BlendMode::default(),
            chrome.page_alpha.clamp(0.0, 1.0),
            Affine::IDENTITY,
            &KRect::new(
                l.body.x as f64,
                l.body.y as f64,
                l.body.right() as f64,
                l.body.bottom() as f64,
            ),
        );
    }
    draw_flopsynth_page(scene, theme, labels, chrome);
    if fading {
        scene.pop_layer();
    }
}

/// What is on the page itself — between the canopy and the strip — which
/// is what fades in when the page changes.
fn draw_flopsynth_page(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &FlopsynthChrome<'_>,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let l = &chrome.layout;
    let t = bridge_type(chrome.view.scale);
    if chrome.view.page == crate::canvas::FlopsynthPage::Presets {
        draw_flop_presets(scene, theme, labels, chrome);
        return;
    }
    // The rack (§3.6): a row per slot down the left, the selected one lit
    // in the effects' ink, each with its grip, its on/off, its name, its
    // wet/dry and a meter along its foot. A carried row is dimmed, with a
    // rule where it would land.
    if !l.rack.is_empty() {
        let ink = p.meter;
        let carried = chrome.carrying_slot.map(|(slot, _)| slot);
        for (index, row) in l.rack.iter().enumerate() {
            let Some(slot) = chrome.view.rack.get(index) else {
                continue;
            };
            if row.frame.is_empty() {
                continue;
            }
            let selected = chrome.view.fx_slot == Some(index);
            let lit = row.frame.contains(chrome.hover_at.0, chrome.hover_at.1);
            fill_rect_rounded(
                scene,
                row.frame,
                m.corner_radius,
                if selected {
                    mix(p.panel, ink, 0.25)
                } else if lit {
                    mix(p.panel, ink, 0.08)
                } else {
                    p.panel.with_alpha(0xe0)
                },
            );
            stroke_rect_rounded(
                scene,
                row.frame,
                m.corner_radius,
                if selected { 1.5 } else { 1.0 },
                if selected { ink } else { p.border },
            );
            let dim = carried == Some(index) || !slot.enabled;
            let text_ink = if dim { p.text_muted } else { p.text };
            // The grip: three dots.
            let cx = row.grip.x + row.grip.width / 2.0;
            let cy = row.grip.y + row.grip.height / 2.0;
            for dy in [-4.0, 0.0, 4.0] {
                fill_rect_rounded(
                    scene,
                    Rect::new(cx - 1.0, cy + dy - 1.0, 2.0, 2.0),
                    1.0,
                    p.text_muted,
                );
            }
            let power_lit = row.power.contains(chrome.hover_at.0, chrome.hover_at.1);
            draw_flop_switch(
                scene,
                theme,
                row.power,
                row.power.width + 12.0,
                slot.enabled,
                power_lit,
            );
            if let Some(text) = labels.get_styled(&slot.name, t.value) {
                draw_text_clipped(
                    scene,
                    text,
                    row.name,
                    row.name.x + 2.0,
                    row.name.y + (row.name.height - text.height) / 2.0,
                    text_ink,
                );
            }
            // The wet/dry: a groove with a bar from the left, dry to wet.
            if !row.mix.is_empty() {
                fill_rect_rounded(scene, row.mix, 2.0, p.window);
                let wet = Rect::new(
                    row.mix.x,
                    row.mix.y,
                    row.mix.width * slot.mix.clamp(0.0, 1.0),
                    row.mix.height,
                );
                fill_rect_rounded(
                    scene,
                    wet,
                    2.0,
                    if dim { ink.with_alpha(0x60) } else { ink },
                );
            }
            // The meter: what the slot put out this block, on a groove.
            if !row.meter.is_empty() {
                fill_rect_rounded(scene, row.meter, 1.0, p.window);
                let level = slot.level.clamp(0.0, 1.0);
                if level > 0.0 {
                    let bar = Rect::new(
                        row.meter.x,
                        row.meter.y,
                        row.meter.width * level,
                        row.meter.height,
                    );
                    fill_rect_rounded(
                        scene,
                        bar,
                        1.0,
                        if level > 0.98 { p.meter_peak } else { p.meter },
                    );
                }
            }
            if carried == Some(index) {
                fill_rect_rounded(scene, row.frame, m.corner_radius, p.window.with_alpha(0x90));
            }
        }
        if let Some((_, Some(landing))) = chrome.carrying_slot {
            let y = l
                .rack
                .get(landing)
                .map(|row| row.frame.y - 2.0)
                .or_else(|| l.rack.last().map(|row| row.frame.bottom() + 2.0));
            if let Some(y) = y
                && let Some(first) = l.rack.first()
            {
                fill_rect(
                    scene,
                    Rect::new(first.frame.x, y - 1.0, first.frame.width, 2.0),
                    p.accent,
                );
            }
        }
    }

    // The `+ effect` button (§8.5): a chip in the accent, because it is the
    // one thing on a bare Effects page and has to read as the thing to press.
    if !l.add_effect.is_empty() {
        let button = l.add_effect;
        let lit = button.contains(chrome.hover_at.0, chrome.hover_at.1);
        fill_glow(
            scene,
            (
                button.x + button.width / 2.0,
                button.y + button.height / 2.0,
            ),
            button.width * 0.6,
            p.accent,
            if lit { 0x50 } else { 0x28 },
        );
        fill_rect_vertical(
            scene,
            button,
            button.height / 2.0,
            p.panel.with_alpha(0xe8),
            mix(p.panel, p.window, 0.35).with_alpha(0xe8),
        );
        stroke_rect_rounded(
            scene,
            button,
            button.height / 2.0,
            1.0,
            if lit {
                lighten(p.accent, 0.3)
            } else {
                p.accent
            },
        );
        if let Some(text) = labels.get(crate::canvas::ADD_EFFECT) {
            draw_text_clipped(
                scene,
                text,
                button,
                button.x + (button.width - text.width).max(0.0) / 2.0,
                button.y + (button.height - text.height) / 2.0,
                if lit { p.text } else { p.accent },
            );
        }
    }

    // The page's own cards, then the inspector's drawer over them with the
    // inspected source's card in it (§3.4) — in that order, because the
    // drawer is opaque and lies over the page.
    let inspected = |index: usize| {
        chrome
            .view
            .cards
            .get(index)
            .is_some_and(|card| card.row == crate::canvas::INSPECTOR_ROW)
    };
    for (index, placed) in l.cards.iter().enumerate() {
        if !inspected(index) {
            draw_flop_card(scene, theme, labels, chrome, index, placed, t);
        }
    }
    if !l.inspector.is_empty() {
        // The drawer: an opaque panel over the page, in the inspected
        // source's ink at its edge, with its card on it. No header of its
        // own — the card's nameplate says what is in it — and the ✕ drawn
        // last, over the card's header.
        let drawer = l.inspector;
        let ink = chrome
            .view
            .inspector
            .and_then(|index| chrome.view.source_families.get(index))
            .map_or(p.modulation, |family| family_ink(*family, p));
        fill_rect_rounded(scene, drawer, m.corner_radius, p.panel);
        stroke_rect_rounded(scene, drawer, m.corner_radius, 1.0, ink.with_alpha(0xa0));
        for (index, placed) in l.cards.iter().enumerate() {
            if inspected(index) {
                draw_flop_card(scene, theme, labels, chrome, index, placed, t);
            }
        }
        // The ✕: two strokes, not a glyph — nothing to shape, nothing to
        // keep in step with a label — lit under the pointer.
        if !l.inspector_close.is_empty() {
            let lit = l
                .inspector_close
                .contains(chrome.hover_at.0, chrome.hover_at.1);
            let x = l.inspector_close.inset(l.inspector_close.width * 0.3);
            let ink = if lit { p.text } else { p.text_muted };
            stroke_polyline(
                scene,
                &[(x.x, x.y), (x.right(), x.bottom())],
                drawer,
                1.5,
                ink,
            );
            stroke_polyline(
                scene,
                &[(x.right(), x.y), (x.x, x.bottom())],
                drawer,
                1.5,
                ink,
            );
        }
    }
}

/// One of Flopsynth's cards: the console, its picture and its cells.
fn draw_flop_card(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &FlopsynthChrome<'_>,
    index: usize,
    placed: &crate::canvas::CardLayout,
    t: BridgeType,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    {
        let Some(card) = chrome.view.cards.get(index) else {
            return;
        };
        if placed.frame.is_empty() {
            return;
        }
        let ink = card_ink(&card.group.name, p);
        // The console's lamp is on while a control in it is held or under
        // the pointer.
        let hot_card = chrome
            .active
            .or(chrome.hover)
            .is_some_and(|(which, _)| which == index);
        bridge::draw_console(
            scene,
            theme,
            labels,
            placed.frame,
            placed.header,
            &card.group.name,
            ink,
            hot_card,
            chrome.skin,
            t.heading,
        );
        // A slot being carried: its own header dimmed, and the header of the
        // slot it would land on lit in its ink — the landing is said before
        // the button comes up, the way a carried badge lights the knobs.
        if let Some((carried, landing)) = chrome.carrying_slot {
            if carried == index {
                fill_rect_rounded(
                    scene,
                    placed.header,
                    m.corner_radius,
                    p.window.with_alpha(128),
                );
            } else if landing == Some(index) {
                stroke_rect_rounded(scene, placed.frame.inset(0.5), m.corner_radius, 2.0, ink);
                fill_rect_rounded(scene, placed.header, m.corner_radius, ink.with_alpha(90));
            }
        }
        if !placed.remove.is_empty() {
            let lit = placed.remove.contains(chrome.hover_at.0, chrome.hover_at.1);
            draw_icon(
                scene,
                crate::icon::Icon::Trash,
                placed.remove.inset(1.0),
                if lit { p.meter_peak } else { p.text_muted },
            );
        }
        draw_flopsynth_picture(scene, theme, labels, placed.picture, &card.picture, ink, t);

        for (param_index, cell) in &placed.cells {
            let Some(param) = card.group.params.get(*param_index) else {
                continue;
            };
            if cell.is_empty() {
                continue;
            }
            let hot = chrome.active == Some((index, *param_index));
            let lit = hot || chrome.hover == Some((index, *param_index));
            // The nameplate's chooser: a chip filling its cell, with no
            // caption — the nameplate is its caption.
            if crate::canvas::is_nameplate_control(param) {
                let chip = Rect::new(
                    cell.x,
                    cell.y + 2.0,
                    cell.width,
                    (cell.height - 4.0).max(0.0),
                );
                draw_flop_chip(
                    scene,
                    theme,
                    labels,
                    chip,
                    &param.display,
                    lit,
                    Some(t.value),
                );
                continue;
            }
            if lit {
                fill_rect_rounded(scene, *cell, m.corner_radius, p.text.with_alpha(0x10));
            }
            // The arc **first**, under everything: it reaches a few pixels
            // past the knob (see `ring_hit`, which is the band it is drawn
            // in), and drawn last it struck through the caption above the
            // knob it belongs to.
            let rings = chrome
                .modulated
                .iter()
                .find(|(which, _)| *which == (index, *param_index))
                .map(|(_, rings)| rings.as_slice())
                .unwrap_or(&[]);
            let takes =
                chrome.assigning.is_some() && chrome.destinations.contains(&(index, *param_index));

            // The caption, the control and the read-out, where
            // `cell_anatomy` puts them for this control's size and kind
            // (§3.1): the three bands of a whole cell, or a Small knob with
            // its words beside it, or a chip or pill under its caption in a
            // half cell. The hit tests read the same rectangles.
            let anatomy = crate::canvas::cell_anatomy(
                *cell,
                card.size_of(*param_index),
                &param.kind,
                chrome.view.scale,
            );
            let (caption, control, readout) = (anatomy.caption, anatomy.control, anatomy.readout);
            let half = cell.height < crate::canvas::FLOP_CELL_H * chrome.view.scale - 0.5;
            if (!rings.is_empty() || takes) && matches!(param.kind, ParamKind::Knob) {
                draw_modulation_rings(
                    scene,
                    theme,
                    control,
                    param.value,
                    rings,
                    &chrome.source_values,
                    takes,
                );
            }
            // A whole cell centres its read-out; a half knob's sits beside
            // the knob, against the cell's right edge.
            let words_x = |band: Rect, width: f32| {
                if half && matches!(param.kind, ParamKind::Knob) {
                    (band.right() - width).max(band.x)
                } else {
                    band.x + ((band.width - width) / 2.0).max(1.0)
                }
            };
            if let Some(label) = labels.get_styled(&param.label, t.caption) {
                draw_text_clipped(
                    scene,
                    label,
                    caption,
                    caption.x + ((caption.width - label.width) / 2.0).max(1.0),
                    caption.y + (caption.height - label.height) / 2.0,
                    if lit { p.text } else { p.text_muted },
                );
            }
            match &param.kind {
                ParamKind::Knob => {
                    // The arc on its way, when it is (§3.1 principle 13).
                    let arc = chrome
                        .arc_values
                        .iter()
                        .find(|(which, _)| *which == (index, *param_index))
                        .map_or(param.value, |(_, value)| *value);
                    draw_flop_knob(
                        scene,
                        theme,
                        control,
                        arc,
                        hot,
                        lit,
                        param.automated,
                        chrome.skin.and_then(|skin| skin.knob.as_ref()),
                    );
                    if let Some(label) = labels.get_styled(&param.display, t.value) {
                        draw_text_clipped(
                            scene,
                            label,
                            readout,
                            words_x(readout, label.width),
                            readout.y + (readout.height - label.height) / 2.0,
                            if hot { p.accent } else { p.text },
                        );
                    }
                }
                ParamKind::Switch => {
                    // The pill at the left of its band and the word beside
                    // it (§3.3: the caption on the pill, not under it).
                    let pill_w = (control.width * 0.55).clamp(18.0, 34.0);
                    let pill = Rect::new(control.x + 2.0, control.y, pill_w, control.height);
                    draw_flop_switch(scene, theme, pill, pill_w + 12.0, param.value >= 0.5, lit);
                    if let Some(label) = labels.get_styled(&param.display, t.value) {
                        let word = Rect::new(
                            pill.right() + 4.0,
                            control.y,
                            (control.right() - pill.right() - 4.0).max(0.0),
                            control.height,
                        );
                        draw_text_clipped(
                            scene,
                            label,
                            word,
                            word.x,
                            word.y + (word.height - label.height) / 2.0,
                            p.text,
                        );
                    }
                }
                ParamKind::Choice(_) => {
                    let inset = crate::canvas::CHIP_INSET;
                    let chip = Rect::new(
                        control.x + inset,
                        control.y,
                        control.width - inset * 2.0,
                        control.height,
                    );
                    draw_flop_chip(
                        scene,
                        theme,
                        labels,
                        chip,
                        &param.display,
                        lit,
                        Some(t.value),
                    );
                }
                // A button (§4.3, the wavetable editor's): a chip with its
                // word centred and no chevron — a chooser opens, this does.
                ParamKind::Action => {
                    let inset = crate::canvas::CHIP_INSET;
                    let chip = Rect::new(
                        control.x + inset,
                        control.y,
                        control.width - inset * 2.0,
                        control.height,
                    );
                    draw_flop_button(
                        scene,
                        theme,
                        labels,
                        chip,
                        &param.display,
                        hot || lit,
                        Some(t.value),
                    );
                }
            }
        }
    }
}

/// A button on a card: the chooser's chip without the chevron, its word
/// centred, lit while the pointer is on it.
fn draw_flop_button(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chip: Rect,
    word: &str,
    lit: bool,
    // The bridge's value style; `None` where the words were shaped small.
    style: Option<crate::text::TextStyle>,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    if chip.is_empty() {
        return;
    }
    fill_rect_vertical(
        scene,
        chip,
        m.corner_radius,
        lighten(p.panel_header, if lit { 0.12 } else { 0.06 }),
        mix(p.panel_header, p.window, 0.4),
    );
    stroke_rect_rounded(
        scene,
        chip,
        m.corner_radius,
        1.0,
        if lit { p.accent } else { p.border },
    );
    let text = match style {
        Some(style) => labels.get_styled(word, style),
        None => labels.get_small(word),
    };
    if let Some(text) = text {
        draw_text_clipped(
            scene,
            text,
            chip,
            chip.x + ((chip.width - text.width) / 2.0).max(1.0),
            chip.y + (chip.height - text.height) / 2.0,
            if lit { p.accent } else { p.text },
        );
    }
}

/// The ink a card's family is drawn in — the rule under its name, and the
/// glow on its knobs' arcs. The three oscillators take the theme's three
/// ramps (§8.1 rule 2), so a route's source badge and its oscillator share a
/// colour without a new token; the filters the accent; everything that
/// *moves* something the modulation violet.
pub fn card_ink(name: &str, p: &crate::theme::Palette) -> Color {
    match name {
        "OSC A" => p.accent,
        "OSC B" => p.playhead,
        "OSC C" => p.note,
        n if n.starts_with("Filter") => p.accent,
        // A source's card in its family's ink (§3.3): the same ink its badge
        // and its rings wear, so the three read as one thing.
        n if n.starts_with("ENV") => p.mod_envelope,
        n if n.starts_with("LFO") => p.mod_lfo,
        "Macros" => p.mod_macro,
        n if n.starts_with("Modulation") => p.modulation,
        n if n.starts_with("FX") => p.meter,
        _ => p.text_muted,
    }
}

/// A knob on Flopsynth's window.
///
/// `draw_knob`'s geometry — the same 270-degree sweep, the same needle — with
/// a domed body and a glow under the value arc, so the arc reads as lit.
#[allow(clippy::too_many_arguments)]
fn draw_flop_knob(
    scene: &mut Scene,
    theme: &Theme,
    area: Rect,
    value: f32,
    hot: bool,
    lit: bool,
    automated: bool,
    cap: Option<&vello::peniko::ImageData>,
) {
    use vello::peniko::{Brush, Gradient};
    let p = &theme.palette;
    if area.is_empty() {
        return;
    }
    let radius = (area.width.min(area.height) / 2.0 - 1.0).max(2.0);
    let cx = area.x + area.width / 2.0;
    let cy = area.y + area.height / 2.0;
    let value = value.clamp(0.0, 1.0);

    let angle_of = |t: f32| (-0.75 + 1.5 * t) * std::f32::consts::PI;
    let point = |t: f32, r: f32| {
        let a = angle_of(t);
        ((cx + r * a.sin()) as f64, (cy - r * a.cos()) as f64)
    };
    let path_of = |from: f32, to: f32, r: f32| {
        let mut path = BezPath::new();
        const STEPS: usize = 24;
        for step in 0..=STEPS {
            let t = from + (to - from) * step as f32 / STEPS as f32;
            let at = point(t, r);
            if step == 0 {
                path.move_to(at);
            } else {
                path.line_to(at);
            }
        }
        path
    };

    if lit {
        fill_glow(scene, (cx, cy), radius * 2.2, p.accent, 0x48);
    }
    // The body: a dome, lit from above.
    let body = vello::kurbo::Circle::new((cx as f64, cy as f64), (radius - 2.0).max(1.0) as f64);
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        p.window.with_alpha(0xa0).to_peniko(),
        None,
        &vello::kurbo::Circle::new((cx as f64, cy as f64), (radius + 0.5) as f64),
    );
    let dome = Gradient::new_radial(
        Point::new(cx as f64, (cy - radius * 0.35) as f64),
        radius * 1.3,
    )
    .with_stops([
        (0.0, lighten(p.panel_header, 0.22).to_peniko()),
        (1.0, mix(p.panel_header, p.window, 0.5).to_peniko()),
    ]);
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        &Brush::Gradient(dome),
        None,
        &body,
    );
    // A cap from the skin folder, if there is one, scaled onto the dome and
    // clipped to it; the dome stays under it as the shading.
    if let Some(cap) = cap
        && cap.width > 0
        && cap.height > 0
    {
        let r = (radius - 2.0).max(1.0) as f64;
        scene.push_layer(
            Fill::NonZero,
            BlendMode::default(),
            1.0,
            Affine::IDENTITY,
            &body,
        );
        scene.draw_image(
            &vello::peniko::ImageBrush {
                image: cap.clone(),
                sampler: vello::peniko::ImageSampler::new()
                    .with_quality(vello::peniko::ImageQuality::Medium),
            },
            Affine::translate((cx as f64 - r, cy as f64 - r))
                * Affine::scale_non_uniform(
                    r * 2.0 / cap.width as f64,
                    r * 2.0 / cap.height as f64,
                ),
        );
        scene.pop_layer();
    }

    // The groove — the automation ring when a lane owns it, §12.2.
    let width = (radius * 0.24).clamp(1.5, 3.0);
    scene.stroke(
        &Stroke::new(width as f64),
        Affine::IDENTITY,
        if automated {
            p.param_automated
        } else {
            p.grid_line_strong
        }
        .to_peniko(),
        None,
        &path_of(0.0, 1.0, radius),
    );
    // The value arc, with its glow under it.
    if value > 0.0 {
        let ink = if hot {
            lighten(p.accent, 0.2)
        } else {
            p.accent
        };
        scene.stroke(
            &Stroke::new((width * 2.6) as f64),
            Affine::IDENTITY,
            ink.with_alpha(0x40).to_peniko(),
            None,
            &path_of(0.0, value, radius),
        );
        scene.stroke(
            &Stroke::new(width as f64),
            Affine::IDENTITY,
            ink.to_peniko(),
            None,
            &path_of(0.0, value, radius),
        );
    }
    // The pointer, so the value is readable at a glance rather than by
    // measuring an arc.
    let mut needle = BezPath::new();
    needle.move_to(point(value, radius * 0.3));
    needle.line_to(point(value, (radius - width - 1.0).max(radius * 0.5)));
    scene.stroke(
        &Stroke::new((width * 0.7).max(1.5) as f64),
        Affine::IDENTITY,
        if hot { lighten(p.accent, 0.4) } else { p.text }.to_peniko(),
        None,
        &needle,
    );
}

/// A chooser: a chip carrying its value, with a wedge that says it opens.
fn draw_flop_chip(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chip: Rect,
    value: &str,
    lit: bool,
    // The bridge's value style; `None` on the corrector's console, which
    // draws at the small label size.
    style: Option<crate::text::TextStyle>,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    if chip.is_empty() {
        return;
    }
    fill_rect_vertical(
        scene,
        chip,
        m.corner_radius,
        lighten(p.panel_header, 0.06),
        mix(p.panel_header, p.window, 0.4),
    );
    stroke_rect_rounded(
        scene,
        chip,
        m.corner_radius,
        1.0,
        if lit { p.accent } else { p.border },
    );
    // The text's room and the chevron's are the canvas's numbers, so what
    // `cell_span_measured` promises fits is what is drawn.
    use crate::canvas::{CHIP_CHEVRON, CHIP_TEXT_INDENT};
    let text = match style {
        Some(style) => labels.get_styled(value, style),
        None => labels.get_small(value),
    };
    if let Some(text) = text {
        draw_text_clipped(
            scene,
            text,
            Rect::new(
                chip.x,
                chip.y,
                (chip.width - CHIP_CHEVRON).max(0.0),
                chip.height,
            ),
            chip.x + CHIP_TEXT_INDENT,
            chip.y + (chip.height - text.height) / 2.0,
            p.text,
        );
    }
    // The wedge, two pixels in from the chip's edge.
    if chip.width >= CHIP_CHEVRON + CHIP_TEXT_INDENT {
        let colour = if lit { p.accent } else { p.text_muted };
        let x = chip.right() - 2.0 - CHEVRON_PX;
        let middle = chip.y + chip.height / 2.0;
        for step in 0..3 {
            let step = step as f32;
            fill_rect(
                scene,
                Rect::new(x + step, middle - 1.0 + step, 1.0, 1.0),
                colour,
            );
            fill_rect(
                scene,
                Rect::new(x + CHEVRON_PX - 1.0 - step, middle - 1.0 + step, 1.0, 1.0),
                colour,
            );
        }
    }
}

/// A switch: a pill with its dot at one end or the other.
fn draw_flop_switch(
    scene: &mut Scene,
    theme: &Theme,
    band: Rect,
    cell_width: f32,
    on: bool,
    lit: bool,
) {
    let p = &theme.palette;
    if band.is_empty() {
        return;
    }
    let width = (cell_width - 12.0).clamp(18.0, 34.0);
    let height = (band.height * 0.55).clamp(10.0, 16.0);
    let cx = band.x + band.width / 2.0;
    let pill = Rect::new(
        cx - width / 2.0,
        band.y + (band.height - height) / 2.0,
        width,
        height,
    );
    if on {
        fill_glow(
            scene,
            (cx, pill.y + height / 2.0),
            width * 0.9,
            p.accent,
            0x40,
        );
    }
    fill_rect_rounded(
        scene,
        pill,
        height / 2.0,
        if on {
            p.accent
        } else {
            mix(p.panel_header, p.window, 0.4)
        },
    );
    stroke_rect_rounded(
        scene,
        pill,
        height / 2.0,
        1.0,
        if lit {
            lighten(p.accent, 0.3)
        } else {
            p.border
        },
    );
    let dot = height - 4.0;
    let x = if on {
        pill.right() - 2.0 - dot
    } else {
        pill.x + 2.0
    };
    fill_rect_rounded(
        scene,
        Rect::new(x, pill.y + 2.0, dot, dot),
        dot / 2.0,
        if on { p.window } else { p.text_muted },
    );
}

/// The Presets page (§8.6): shelves, the list, and the loaded preset described.
fn draw_flop_presets(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &FlopsynthChrome<'_>,
) {
    use crate::canvas::PresetsHit;
    let p = &theme.palette;
    let m = &theme.metrics;
    let page = &chrome.layout.presets;
    let view = chrome.view;
    let hover = crate::canvas::presets_hit(&chrome.layout, chrome.hover_at.0, chrome.hover_at.1);

    let pane = |scene: &mut Scene, rect: Rect| {
        if rect.is_empty() {
            return;
        }
        fill_rect_vertical(
            scene,
            rect,
            m.corner_radius + 2.0,
            p.panel.with_alpha(0xe8),
            mix(p.panel, p.window, 0.35).with_alpha(0xe8),
        );
        stroke_rect_rounded(scene, rect, m.corner_radius + 2.0, 1.0, p.border);
    };

    // The shelves.
    pane(scene, page.column);
    for (index, (shelf, rect)) in page.shelves.iter().enumerate() {
        if rect.is_empty() {
            continue;
        }
        let here = *shelf == view.browse.shelf;
        if here {
            fill_rect_rounded(scene, *rect, m.corner_radius, p.accent.with_alpha(0x40));
            fill_rect(
                scene,
                Rect::new(rect.x, rect.y + 3.0, 2.0, rect.height - 6.0),
                p.accent,
            );
        } else if hover == Some(PresetsHit::Shelf(index)) {
            fill_rect_rounded(scene, *rect, m.corner_radius, p.text.with_alpha(0x10));
        }
        if let Some(text) = labels.get(&shelf.label()) {
            draw_text_clipped(
                scene,
                text,
                *rect,
                rect.x + 8.0,
                rect.y + (rect.height - text.height) / 2.0,
                if here { p.text } else { p.text_muted },
            );
        }
    }

    // The list, with its search across the top.
    pane(
        scene,
        Rect::new(
            page.list.x,
            page.search.y - 4.0,
            page.list.width,
            page.list.bottom() - page.search.y + 4.0,
        ),
    );
    if !page.search.is_empty()
        && let Some(field) = &chrome.search_field
    {
        draw_text_field(scene, theme, labels, page.search, field);
    } else if !page.search.is_empty() {
        let typing = !view.browse.query.is_empty();
        // Lit whenever it has the keyboard, not only once something is typed —
        // that is what says a click landed and this is where keys now go.
        let lit = typing || chrome.searching;
        fill_rect_rounded(
            scene,
            page.search,
            m.corner_radius,
            p.window.with_alpha(0xd8),
        );
        stroke_rect_rounded(
            scene,
            page.search,
            m.corner_radius,
            1.0,
            if lit { p.accent } else { p.border },
        );
        // The hint when empty and unfocused; a caret when it has the keyboard,
        // so a focused-but-empty box is not indistinguishable from a dead one.
        let caption = if chrome.searching {
            focused_search_caption(&view.browse.query)
        } else {
            search_caption(&view.browse.query)
        };
        if let Some(text) = labels.get(&caption) {
            draw_text_clipped(
                scene,
                text,
                page.search,
                page.search.x + 8.0,
                page.search.y + (page.search.height - text.height) / 2.0,
                if lit { p.text } else { p.text_muted },
            );
        }
    }
    // The more chip (§5) at the search row's right end, drawn like the
    // search box, lit under the pointer.
    if !page.more.is_empty() {
        let lit = hover == Some(PresetsHit::More);
        fill_rect_rounded(scene, page.more, m.corner_radius, p.window.with_alpha(0xd8));
        stroke_rect_rounded(
            scene,
            page.more,
            m.corner_radius,
            1.0,
            if lit { p.accent } else { p.border },
        );
        if let Some(text) = labels.get(crate::canvas::MORE_CHIP) {
            draw_text_clipped(
                scene,
                text,
                page.more,
                page.more.x + ((page.more.width - text.width) / 2.0).max(1.0),
                page.more.y + (page.more.height - text.height) / 2.0,
                if lit { p.text } else { p.text_muted },
            );
        }
    }
    for (which, rect) in &page.rows {
        if rect.is_empty() {
            continue;
        }
        let Some(preset) = view.bank.get(*which) else {
            continue;
        };
        let loaded = chrome.loaded == Some(*which);
        let selected = view.browse.selected == Some(*which);
        if preset.favourite {
            fill_rect_rounded(
                scene,
                *rect,
                m.corner_radius,
                p.accent.with_alpha(FAVORITE_WASH),
            );
        }
        // The selection is the shelf column's wash and bar — the row being
        // listened to and described; the loaded preset keeps its outline,
        // so a row can be both and a glance tells which is which.
        if selected {
            fill_rect_rounded(scene, *rect, m.corner_radius, p.accent.with_alpha(0x40));
            fill_rect(
                scene,
                Rect::new(rect.x, rect.y + 3.0, 2.0, rect.height - 6.0),
                p.accent,
            );
        } else if !loaded
            && matches!(hover, Some(PresetsHit::Row(w) | PresetsHit::Star(w)) if w == *which)
        {
            fill_rect_rounded(scene, *rect, m.corner_radius, p.text.with_alpha(0x10));
        }
        if loaded {
            stroke_rect_rounded(scene, *rect, m.corner_radius, 1.0, p.accent);
        }
        let star = Rect::new(
            rect.right() - crate::canvas::STAR_WIDTH,
            rect.y,
            crate::canvas::STAR_WIDTH,
            rect.height,
        );
        let (icon, ink) = if preset.favourite {
            (crate::icon::Icon::StarFilled, p.accent)
        } else {
            (crate::icon::Icon::Star, p.text_muted)
        };
        draw_icon(scene, icon, star.inset(STAR_INSET), ink);
        let mut right = star.x;
        // On a shelf that mixes categories, the row says which it is from —
        // quietly, at the right, where the eye goes after the name.
        if matches!(
            view.browse.shelf,
            crate::canvas::PresetShelf::All
                | crate::canvas::PresetShelf::Favourites
                | crate::canvas::PresetShelf::Mine
        ) && let Some(tag) = labels.get_small(&preset.category)
        {
            right -= tag.width + 10.0;
            draw_text_clipped(
                scene,
                tag,
                *rect,
                right,
                rect.y + (rect.height - tag.height) / 2.0,
                p.text_muted,
            );
        }
        if preset.origin == fontelle_types::PresetOrigin::User
            && let Some(tag) = labels.get_small(MINE_TAG)
        {
            right -= tag.width + 6.0;
            draw_text_clipped(
                scene,
                tag,
                *rect,
                right,
                rect.y + (rect.height - tag.height) / 2.0,
                p.text_muted,
            );
        }
        if let Some(text) = labels.get(&preset.name) {
            draw_text_clipped(
                scene,
                text,
                Rect::new(rect.x, rect.y, (right - rect.x - 4.0).max(0.0), rect.height),
                rect.x + 8.0,
                rect.y + (rect.height - text.height) / 2.0,
                if loaded { p.accent } else { p.text },
            );
        }
    }
    if page.rows.is_empty()
        && let Some(text) = labels.get_small(NO_PRESETS_MATCH)
    {
        draw_text_clipped(
            scene,
            text,
            page.list,
            page.list.x + 12.0,
            page.list.y + 8.0,
            p.text_muted,
        );
    }
    // The thumb, when there is more list than panel.
    let max = page.max_scroll();
    if max > 0.0 && page.content_height > 0.0 {
        let track = Rect::new(
            page.list.right() - 6.0,
            page.list.y + 4.0,
            4.0,
            page.list.height - 8.0,
        );
        let height =
            (track.height * (track.height / page.content_height).clamp(0.0, 1.0)).max(18.0);
        let y =
            track.y + (track.height - height).max(0.0) * (view.browse.scroll.clamp(0.0, max) / max);
        fill_rect_rounded(
            scene,
            Rect::new(track.x, y, track.width, height),
            2.0,
            p.text_muted.with_alpha(0xa0),
        );
    }

    // The loaded preset, described.
    pane(scene, page.about);
    if !page.about.is_empty() {
        let mut y = page.about.y + 10.0;
        for (index, line) in chrome.about.iter().enumerate() {
            if let Some(text) = labels.get(line) {
                draw_text_clipped(
                    scene,
                    text,
                    page.about,
                    page.about.x + 12.0,
                    y,
                    if index == 0 { p.text } else { p.text_muted },
                );
            }
            y += m.row_height;
            if index == 0 {
                fill_rect(
                    scene,
                    Rect::new(page.about.x + 12.0, y - 4.0, 28.0, 2.0),
                    p.accent,
                );
                y += 4.0;
                // The thumbnail (§5.2), under the name: the ten-band shape
                // as faint bars behind, and the preview note's envelope
                // mirrored over them in the accent — a picture of the sound
                // before its words.
                if let Some(thumbnail) = &chrome.thumbnail {
                    let picture = Rect::new(
                        page.about.x + 12.0,
                        y + 2.0,
                        (page.about.width - 24.0).max(0.0),
                        THUMBNAIL_HEIGHT,
                    );
                    draw_preset_thumbnail(scene, theme, picture, thumbnail);
                    y += THUMBNAIL_HEIGHT + 10.0;
                }
            }
        }
    }
}

/// How tall the inspector's thumbnail is.
const THUMBNAIL_HEIGHT: f32 = 56.0;

fn draw_preset_thumbnail(
    scene: &mut Scene,
    theme: &Theme,
    rect: Rect,
    thumbnail: &crate::canvas::PresetThumbnail,
) {
    let p = &theme.palette;
    if rect.is_empty() {
        return;
    }
    fill_rect_rounded(scene, rect, 3.0, p.window.with_alpha(0xa0));
    // The bands: one bar each across the width, tallest at the loudest.
    let inner = rect.inset(3.0);
    if !thumbnail.bands.is_empty() {
        let top = thumbnail
            .bands
            .iter()
            .cloned()
            .fold(0.0f32, f32::max)
            .max(1e-6);
        let step = inner.width / thumbnail.bands.len() as f32;
        for (i, band) in thumbnail.bands.iter().enumerate() {
            let h = inner.height * (band / top).clamp(0.0, 1.0);
            fill_rect(
                scene,
                Rect::new(
                    inner.x + step * i as f32 + 1.0,
                    inner.bottom() - h,
                    step - 2.0,
                    h,
                ),
                p.text_muted.with_alpha(0x30),
            );
        }
    }
    // The envelope, mirrored about the middle the way a clip is drawn.
    if !thumbnail.peaks.is_empty() {
        let pairs: Vec<(f32, f32)> = thumbnail.peaks.iter().map(|v| (-v, *v)).collect();
        let (top, bottom) = crate::canvas::sound_outline_points(inner, &pairs);
        if !top.is_empty() {
            let mut path = BezPath::new();
            path.move_to(Point::new(top[0].0 as f64, top[0].1 as f64));
            for (x, y) in &top[1..] {
                path.line_to(Point::new(*x as f64, *y as f64));
            }
            for (x, y) in bottom.iter().rev() {
                path.line_to(Point::new(*x as f64, *y as f64));
            }
            path.close_path();
            scene.fill(
                Fill::NonZero,
                Affine::IDENTITY,
                p.accent.with_alpha(0x70).to_peniko(),
                None,
                &path,
            );
            stroke_polyline(scene, &top, inner, 1.0, lighten(p.accent, 0.2));
        }
    }
}

// ---------------------------------------------------------------- the tuner
//
// `docs/tune-plan.md` §7.1: "robotic and futuristic like the interior of a
// sci-fi spaceship". A builder cannot draw that from the adjective, so what
// follows is that adjective in primitives this file already has — a lattice
// instead of a sky, chamfered consoles instead of glass panes, scanlines over
// every display, and one big instrument in the middle.
//
// **No new palette tokens.** Flopsynth added one and paid a theme-format bump
// for it; this window is drawn from the inks the palette already has, so a
// person's own theme recolours it.

/// What the corrector's window draws.
pub struct TuneChrome<'a> {
    pub layout: crate::canvas::TuneLayout,
    pub view: &'a crate::canvas::TuneView,
    /// Which control the pointer is over, as `(card, param)`.
    pub hover: Option<(usize, usize)>,
    /// Which control is being dragged.
    pub active: Option<(usize, usize)>,
    /// Where the pointer is, for the key it is over and the frame under it.
    pub hover_at: (f32, f32),
}

/// How wide one cell of the lattice is.
const LATTICE: f32 = 28.0;
/// Where the horizon sits, as a share of the ground's height.
const HORIZON: f32 = 0.60;
/// The chamfer on a console's two cut corners.
const CHAMFER: f32 = 6.0;

/// The ink a card's family is drawn in — [`card_ink`]'s sibling, and the same
/// rule: the ones that *move* something take the modulation violet, the scale
/// and the correction take the accent, and the plumbing takes the muted text.
fn tune_ink(name: &str, p: &crate::theme::Palette) -> Color {
    match name {
        "Scale" | "Correction" => p.accent,
        "Vibrato" | "Voice" => p.modulation,
        "MIDI" => p.playhead,
        // The one card that is not about pitch at all: it colours what has
        // already been corrected, so it takes the ink this program uses for
        // level and drive rather than either of the pitch inks.
        "Character" => p.meter_peak,
        _ => p.text_muted,
    }
}

/// The ground: a near-black grade with a lattice over it and one horizon.
///
/// No stars — that is Flopsynth's sky, and the two windows should be tellable
/// apart at a glance.
fn draw_tune_ground(scene: &mut Scene, theme: &Theme, body: Rect) {
    let p = &theme.palette;
    let ground = Rect::new(
        body.x - theme.metrics.panel_margin,
        body.y - theme.metrics.panel_margin,
        body.width + theme.metrics.panel_margin * 2.0,
        body.height + theme.metrics.panel_margin * 2.0,
    );
    fill_rect_vertical(scene, ground, 0.0, mix(p.window, p.accent, 0.06), p.window);
    // The lattice: a grid of cells stroked faintly, with every other row
    // offset by half a cell so it reads as a honeycomb rather than as graph
    // paper.
    let ink = p.text.with_alpha(0x10);
    let mut y = ground.y;
    let mut row = 0usize;
    while y < ground.bottom() {
        fill_rect(scene, Rect::new(ground.x, y, ground.width, 1.0), ink);
        let offset = if row.is_multiple_of(2) {
            0.0
        } else {
            LATTICE / 2.0
        };
        let mut x = ground.x + offset;
        while x < ground.right() {
            fill_rect(scene, Rect::new(x, y, 1.0, LATTICE), ink);
            x += LATTICE;
        }
        y += LATTICE;
        row += 1;
    }
    // One horizon, lit from under.
    let horizon = ground.y + ground.height * HORIZON;
    fill_glow(
        scene,
        (ground.x + ground.width / 2.0, horizon + 24.0),
        ground.width * 0.7,
        p.accent,
        0x22,
    );
    fill_rect(
        scene,
        Rect::new(ground.x, horizon, ground.width, 1.0),
        p.accent.with_alpha(0x50),
    );
}

/// Scanlines over a display area: every third row, one pixel, in the window's
/// own colour. What makes a rectangle read as a screen.
fn draw_scanlines(scene: &mut Scene, theme: &Theme, area: Rect) {
    if area.is_empty() {
        return;
    }
    let ink = theme.palette.window.with_alpha(0x30);
    let mut y = area.y;
    while y < area.bottom() {
        fill_rect(scene, Rect::new(area.x, y, area.width, 1.0), ink);
        y += 3.0;
    }
}

/// One console: a chamfered pane with an edge light along its top and down
/// its left.
///
/// **Chamfered rather than rounded**, and cut at two corners rather than four:
/// a bevel that goes all the way round is a rounded rectangle with corners,
/// and the asymmetry is what makes a panel read as machined.
fn draw_tune_card(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    frame: Rect,
    header: Rect,
    name: &str,
) {
    let p = &theme.palette;
    let ink = tune_ink(name, p);
    let mut path = BezPath::new();
    let (x, y, r, b) = (
        frame.x as f64,
        frame.y as f64,
        frame.right() as f64,
        frame.bottom() as f64,
    );
    let c = CHAMFER as f64;
    path.move_to(Point::new(x + c, y));
    path.line_to(Point::new(r, y));
    path.line_to(Point::new(r, b - c));
    path.line_to(Point::new(r - c, b));
    path.line_to(Point::new(x, b));
    path.line_to(Point::new(x, y + c));
    path.close_path();
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        p.panel.with_alpha(0xd8).to_peniko(),
        None,
        &path,
    );
    scene.stroke(
        &Stroke::new(1.0),
        Affine::IDENTITY,
        p.border.to_peniko(),
        None,
        &path,
    );
    // The edge light: the top and the left, with a glow behind them.
    fill_glow(
        scene,
        (frame.x + 6.0, frame.y + 6.0),
        frame.width.min(frame.height) * 0.5,
        ink,
        0x1c,
    );
    fill_rect(
        scene,
        Rect::new(
            frame.x + CHAMFER,
            frame.y,
            (frame.width - CHAMFER).max(0.0),
            1.0,
        ),
        ink.with_alpha(0xb0),
    );
    fill_rect(
        scene,
        Rect::new(
            frame.x,
            frame.y + CHAMFER,
            1.0,
            (frame.height - CHAMFER * 2.0).max(0.0),
        ),
        ink.with_alpha(0x70),
    );
    if let Some(text) = labels.get_small(&name.to_uppercase()) {
        draw_text_clipped(
            scene,
            text,
            header,
            header.x + CHAMFER + 4.0,
            header.y + (header.height - text.height) / 2.0,
            ink,
        );
    }
}

/// The keyboard: two octaves, the enabled keys lit, the root ringed, the held
/// keys pulsing and the target brightest.
fn draw_tune_keyboard(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &TuneChrome<'_>) {
    let p = &theme.palette;
    let view = chrome.view;
    let band = chrome.layout.keyboard;
    if band.is_empty() {
        return;
    }
    // Read once for the whole keyboard rather than per key: both are answers
    // about the newest frame, and asking twenty-four times would be twenty-four
    // chances to read a different one.
    let target = crate::canvas::target_class(view);
    let sung = crate::canvas::sung_class(view);
    fill_rect(scene, band, p.window.with_alpha(0x80));
    // The naturals first and the accidentals over them, which is the order a
    // keyboard is built in and the reverse of the order it is hit-tested in.
    for pass in [false, true] {
        for (index, key) in chrome.layout.keys.iter().enumerate() {
            let class = (index % 12) as u8;
            let accidental = key.height < band.height - 0.5;
            if accidental != pass || key.is_empty() {
                continue;
            }
            let enabled = view.mask & (1 << class) != 0;
            let held = view.held & (1 << class) != 0;
            let fill = if held {
                p.playhead.with_alpha(0xc0)
            } else if enabled {
                p.accent.with_alpha(if accidental { 0x40 } else { 0x60 })
            } else {
                p.panel.with_alpha(0x80)
            };
            fill_rect(scene, *key, fill);
            stroke_rect_rounded(scene, *key, 1.0, 1.0, p.border);
            if enabled {
                fill_rect(
                    scene,
                    Rect::new(key.x, key.y, key.width, 1.0),
                    p.accent.with_alpha(0xa0),
                );
            }
            // The root gets a ring inside it: the one key on the picture that
            // says what the song is in.
            if class == view.root % 12 {
                stroke_rect_rounded(scene, key.inset(3.0), 1.0, 1.0, p.accent);
            }
            // The note being **forced**, brightest of all (§7.4). Drawn as an
            // edge rather than a fill so it reads over whatever the key
            // already is — a target that is also held would otherwise be
            // indistinguishable from one that is merely held.
            if target == Some(class) {
                stroke_rect_rounded(scene, key.inset(1.0), 1.0, 2.0, p.meter_peak);
            }
            // And a dot where the singer actually is, which is the whole
            // point of putting a keyboard under a pitch trace: the distance
            // between the dot and the bright key *is* the correction.
            if sung == Some(class) {
                let r = (key.width * 0.16).clamp(2.0, 4.0);
                fill_rect_rounded(
                    scene,
                    Rect::new(
                        key.x + key.width / 2.0 - r,
                        key.bottom() - r * 3.0,
                        r * 2.0,
                        r * 2.0,
                    ),
                    r,
                    p.text_muted,
                );
            }
            // The note's name on the naturals, which is what turns a row of
            // boxes into something a person can pick a scale off without
            // counting from the left.
            if !accidental
                && let Some(text) = labels.get_small(fontelle_types::TUNE_ROOTS[class as usize])
                && text.width + 2.0 < key.width
            {
                draw_text_clipped(
                    scene,
                    text,
                    *key,
                    key.x + (key.width - text.width) / 2.0,
                    key.bottom() - text.height - 2.0,
                    if enabled {
                        p.text.with_alpha(0xc0)
                    } else {
                        p.text_muted.with_alpha(0x70)
                    },
                );
            }
            if key.contains(chrome.hover_at.0, chrome.hover_at.1) {
                fill_rect(scene, *key, p.text.with_alpha(0x18));
            }
        }
    }
    draw_scanlines(scene, theme, band);
}

/// The pitch trace: the rails, the sung line, the corrected line over it, and
/// the reticle at the right-hand edge.
/// One unbroken run of the trace: the sung line and the corrected line over
/// the same hops, which are drawn as a pair and must break as a pair.
type TraceRun = (Vec<(f32, f32)>, Vec<(f32, f32)>);

fn draw_tune_viewport(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &TuneChrome<'_>) {
    let p = &theme.palette;
    let view = chrome.view;
    let area = chrome.layout.viewport;
    if area.is_empty() {
        return;
    }
    fill_rect(scene, area, p.window.with_alpha(0xa0));

    // The rails, one per enabled pitch class, the root's brighter.
    for (y, root) in crate::canvas::viewport_rails(area, view) {
        fill_rect(
            scene,
            Rect::new(area.x, y, area.width, 1.0),
            if root {
                p.accent.with_alpha(0x90)
            } else {
                p.accent.with_alpha(0x40)
            },
        );
    }

    let points = crate::canvas::viewport_points(area, view);

    // **MIDI**, under everything: the hops whose target came from a held key,
    // as a band in the playhead ink for as long as the key was down (§7.3).
    // Drawn first so the two pitch lines stay legible over it — the bars are
    // context for the trace, not a thing to read on their own.
    {
        let mut run: Option<(f32, f32)> = None;
        for point in points
            .iter()
            .chain(std::iter::once(&crate::canvas::TracePoint {
                x: area.right(),
                sung: None,
                corrected: None,
                locked: false,
                from_midi: false,
            }))
        {
            match (point.from_midi, run) {
                (true, None) => run = Some((point.x, point.x)),
                (true, Some((from, _))) => run = Some((from, point.x)),
                (false, Some((from, to))) => {
                    if to > from {
                        fill_rect(
                            scene,
                            Rect::new(from, area.y, to - from, area.height),
                            p.playhead.with_alpha(0x1e),
                        );
                    }
                    run = None;
                }
                (false, None) => {}
            }
        }
    }

    // The two lines. A gap in the trace is a gap in the line: a run of voiced
    // hops is one polyline and the next run is another, because joining them
    // would draw a note through the silence between two words.
    let mut sung: Vec<(f32, f32)> = Vec::new();
    let mut corrected: Vec<(f32, f32)> = Vec::new();
    let mut runs: Vec<TraceRun> = Vec::new();
    for point in &points {
        match (point.sung, point.corrected) {
            (Some(a), Some(b)) => {
                sung.push((point.x, a));
                corrected.push((point.x, b));
            }
            _ => {
                if sung.len() > 1 {
                    runs.push((std::mem::take(&mut sung), std::mem::take(&mut corrected)));
                } else {
                    sung.clear();
                    corrected.clear();
                }
            }
        }
    }
    if sung.len() > 1 {
        runs.push((sung, corrected));
    }
    for (sung, corrected) in &runs {
        stroke_polyline(scene, sung, area, 1.0, p.text_muted.with_alpha(0xa0));
        glow_polyline(scene, corrected, area, p.accent);
    }

    // The reticle: a bracket pair at the right-hand edge on the corrected
    // pitch, closed when the note is locked.
    if let Some(last) = points.last()
        && let Some(y) = last.corrected
    {
        let gap = if last.locked { 3.0 } else { 9.0 };
        let ink = p.meter_peak;
        for side in [-1.0f32, 1.0] {
            let x = area.right() - 14.0 + side * gap;
            fill_rect(scene, Rect::new(x, y - 6.0, 1.0, 12.0), ink);
            fill_rect(
                scene,
                Rect::new(x.min(x + side * 4.0), y - 6.0, 4.0, 1.0),
                ink,
            );
            fill_rect(
                scene,
                Rect::new(x.min(x + side * 4.0), y + 5.0, 4.0, 1.0),
                ink,
            );
        }
        // **How far off, and onto what** — "−23 ¢ → A3" (§7.3). Beside the
        // brackets, and to their left, because the brackets sit at the right
        // edge and there is nothing to the right of them. It is the one number
        // on the console somebody reads while singing.
        if let Some(caption) = crate::canvas::tune_readout(view)
            && let Some(text) = labels.get_small(&caption)
        {
            let x = (area.right() - 34.0 - text.width).max(area.x + 4.0);
            let y = (y - text.height / 2.0).clamp(area.y + 2.0, area.bottom() - text.height - 2.0);
            fill_rect_rounded(
                scene,
                Rect::new(x - 4.0, y - 2.0, text.width + 8.0, text.height + 4.0),
                3.0,
                p.window.with_alpha(0xb0),
            );
            draw_text_clipped(
                scene,
                text,
                area,
                x,
                y,
                if last.locked { p.meter_peak } else { p.text },
            );
        }
    }

    draw_scanlines(scene, theme, area);
    // The frame: a two-pixel inset rule in the accent, with a glow at each
    // corner — the console treatment, hardest, on the one thing that is an
    // instrument rather than a control.
    for corner in [
        (area.x, area.y),
        (area.right(), area.y),
        (area.x, area.bottom()),
        (area.right(), area.bottom()),
    ] {
        fill_glow(scene, corner, 40.0, p.accent, 0x2a);
    }
    stroke_rect_rounded(scene, area, 2.0, 2.0, p.accent.with_alpha(0x80));

    // What it costs and what is laying the grains, in the frame's top-right.
    let caption = crate::canvas::tune_caption(view);
    if let Some(text) = labels.get_small(&caption) {
        draw_text_clipped(
            scene,
            text,
            area,
            area.right() - text.width - 12.0,
            area.y + 8.0,
            p.text_muted,
        );
    }
}

/// The whole console.
fn draw_tune(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &TuneChrome<'_>) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let l = &chrome.layout;
    if l.body.is_empty() {
        return;
    }
    draw_tune_ground(scene, theme, l.body);
    draw_tune_viewport(scene, theme, labels, chrome);
    draw_tune_keyboard(scene, theme, labels, chrome);
    // *Listen for key*, over the trace's corner: the accent while it
    // listens, a quiet chip until then.
    if !l.listen.is_empty() {
        let listening = chrome.view.listen.is_some();
        let caption = chrome
            .view
            .listen
            .clone()
            .unwrap_or_else(|| crate::canvas::listen_caption(None));
        let hot = crate::canvas::tune_hit(
            &chrome.layout,
            chrome.view,
            chrome.hover_at.0,
            chrome.hover_at.1,
        ) == Some(crate::canvas::TuneHit::Listen);
        let fill = if listening {
            p.accent
        } else if hot {
            p.row_accidental
        } else {
            p.panel
        };
        fill_rect_rounded(scene, l.listen, m.corner_radius, fill);
        stroke_rect_rounded(scene, l.listen, m.corner_radius, 1.0, p.grid_line);
        // Shaped small, with the window's other strings (`tune_strings`).
        if let Some(text) = labels.get_small(&caption) {
            let x = l.listen.x + (l.listen.width - text.width).max(0.0) / 2.0;
            let y = l.listen.y + (l.listen.height - text.height) / 2.0;
            let ink = if listening { p.window } else { p.text };
            draw_text_clipped(scene, text, l.listen, x, y, ink);
        }
    }

    for (index, placed) in l.cards.iter().enumerate() {
        let Some(card) = chrome.view.cards.get(index) else {
            continue;
        };
        if placed.frame.is_empty() {
            continue;
        }
        draw_tune_card(
            scene,
            theme,
            labels,
            placed.frame,
            placed.header,
            &card.group.name,
        );
        for (param_index, cell) in &placed.cells {
            let Some(param) = card.group.params.get(*param_index) else {
                continue;
            };
            if cell.is_empty() {
                continue;
            }
            let hot = chrome.active == Some((index, *param_index));
            let lit = hot || chrome.hover == Some((index, *param_index));
            // The nameplate's chooser: a chip filling its cell, with no
            // caption — the nameplate is its caption.
            if crate::canvas::is_nameplate_control(param) {
                let chip = Rect::new(
                    cell.x,
                    cell.y + 2.0,
                    cell.width,
                    (cell.height - 4.0).max(0.0),
                );
                draw_flop_chip(scene, theme, labels, chip, &param.display, lit, None);
                continue;
            }
            if lit {
                fill_rect_rounded(scene, *cell, m.corner_radius, p.text.with_alpha(0x10));
            }
            let control = crate::canvas::flop_knob_rect(*cell);
            let caption = Rect::new(cell.x, cell.y, cell.width, control.y - cell.y);
            let readout = Rect::new(
                cell.x,
                control.bottom(),
                cell.width,
                (cell.bottom() - control.bottom()).max(0.0),
            );
            if let Some(label) = labels.get_small(&param.label) {
                draw_text_clipped(
                    scene,
                    label,
                    caption,
                    caption.x + ((caption.width - label.width) / 2.0).max(1.0),
                    caption.y + (caption.height - label.height) / 2.0,
                    if lit { p.text } else { p.text_muted },
                );
            }
            match &param.kind {
                ParamKind::Knob => {
                    draw_flop_knob(
                        scene,
                        theme,
                        control,
                        param.value,
                        hot,
                        lit,
                        param.automated,
                        None,
                    );
                    if let Some(label) = labels.get_small(&param.display) {
                        draw_text_clipped(
                            scene,
                            label,
                            readout,
                            readout.x + ((readout.width - label.width) / 2.0).max(1.0),
                            readout.y + (readout.height - label.height) / 2.0,
                            if hot { p.accent } else { p.text },
                        );
                    }
                }
                ParamKind::Switch => {
                    draw_flop_switch(scene, theme, control, cell.width, param.value >= 0.5, lit);
                    if let Some(label) = labels.get_small(&param.display) {
                        draw_text_clipped(
                            scene,
                            label,
                            readout,
                            readout.x + ((readout.width - label.width) / 2.0).max(1.0),
                            readout.y + (readout.height - label.height) / 2.0,
                            p.text,
                        );
                    }
                }
                ParamKind::Choice(_) => {
                    let inset = crate::canvas::CHIP_INSET;
                    let chip = Rect::new(
                        cell.x + inset,
                        control.y,
                        cell.width - inset * 2.0,
                        control.height,
                    );
                    draw_flop_chip(scene, theme, labels, chip, &param.display, lit, None);
                }
                ParamKind::Action => {
                    let inset = crate::canvas::CHIP_INSET;
                    let chip = Rect::new(
                        cell.x + inset,
                        control.y,
                        cell.width - inset * 2.0,
                        control.height,
                    );
                    draw_flop_button(scene, theme, labels, chip, &param.display, hot || lit, None);
                }
            }
        }
    }
}

// ------------------------------------------------------------- the notepad

/// The notepad's window (`docs/effects-catalogue.md` §2.8).
///
/// > *"should have clean ux and pretty visual design thats simplistic and
/// > looks like a computer terminal notepad."*
///
/// A sheet with a rule round it, monospace text on a fixed grid, a block
/// caret that blinks, and a footer that turns the pages. Nothing is measured
/// here: every row was shaped by the window and every rectangle worked out by
/// `canvas::notepad_layout`, which is what lets the whole thing be checked
/// without a GPU.
fn draw_notepad(scene: &mut Scene, theme: &Theme, labels: &Labels, chrome: &NotepadChrome<'_>) {
    let l = &chrome.layout;
    let ink = &chrome.ink;
    let m = &theme.metrics;
    if l.body.is_empty() {
        return;
    }

    fill_rect(scene, l.body, ink.ground);
    // The page, with a rule round it: a terminal's screen inside its bezel,
    // and the one thing that says "the words go here".
    fill_rect_rounded(scene, l.sheet, m.corner_radius, ink.paper);
    stroke_rect_rounded(scene, l.sheet, m.corner_radius, 1.0, ink.edge);

    draw_notepad_page(scene, labels, chrome);
    draw_notepad_footer(scene, theme, labels, chrome);
}

/// The words, the selection under them and the caret over them.
fn draw_notepad_page(scene: &mut Scene, labels: &Labels, chrome: &NotepadChrome<'_>) {
    let l = &chrome.layout;
    let ink = &chrome.ink;
    let text = &chrome.view.text;
    if l.text.is_empty() {
        return;
    }
    // Where a column sits, and how far down a visible row is.
    let x_of = |column: usize| l.text.x + column as f32 * l.advance;
    let y_of = |row: usize| l.text.y + (row - chrome.scroll) as f32 * l.line_height;

    for row in chrome.scroll..(chrome.scroll + l.lines).min(chrome.rows.len()) {
        let bounds = chrome.rows[row];
        let line = &text[bounds.from.min(text.len())..bounds.to.min(text.len())];
        let top = y_of(row);

        // The selection first, under the text: a wash rather than an
        // inversion, so the words keep the colour they were written in.
        if let Some((from, to)) = chrome.selection {
            let from = from.max(bounds.from);
            let to = to.min(bounds.to);
            if from < to {
                let start = text[bounds.from..from].chars().count();
                let width = text[from..to].chars().count();
                let band = Rect::new(x_of(start), top, width as f32 * l.advance, l.line_height)
                    .intersection(&l.text);
                if !band.is_empty() {
                    fill_rect(scene, band, ink.caret.with_alpha(0x44));
                }
            }
        }

        if let Some(shaped) = labels.get_mono(line, chrome.text_px) {
            draw_text_clipped(
                scene,
                shaped,
                l.text,
                l.text.x,
                // Centred in its own line, so the leading is split above and
                // below rather than all falling on one side of the row.
                top + (l.line_height - chrome.text_px) / 2.0,
                ink.ink,
            );
        }
    }

    // The mark down the edge, when the page is longer than its window. A
    // page scrolled down with nothing to say so looks like a page whose
    // first lines have been lost.
    if let Some(bar) = crate::canvas::notepad_scrollbar(l, chrome.rows.len(), chrome.scroll) {
        fill_rect_rounded(scene, bar, bar.width / 2.0, ink.faint.with_alpha(0x88));
    }

    // And the caret over everything, on its on half, and never while there is
    // a selection — a caret inside a highlighted range is two answers to
    // "where does the next character go".
    let Some(caret) = chrome.caret else { return };
    if !chrome.caret_on || chrome.selection.is_some() {
        return;
    }
    let row = crate::canvas::notepad_row_of(chrome.rows, caret);
    if row < chrome.scroll || row >= chrome.scroll + l.lines {
        return;
    }
    let column = crate::canvas::notepad_column_of(text, chrome.rows, caret);
    // A **block**, at the width of one character, because that is what a
    // terminal's cursor is — and translucent, so the letter it is sitting on
    // is still legible under it.
    let block = Rect::new(x_of(column), y_of(row), l.advance, l.line_height).intersection(&l.text);
    if !block.is_empty() {
        fill_rect(scene, block, ink.caret.with_alpha(0xaa));
    }
}

/// The row under the sheet: which page, the two that add and take one away,
/// and the two chips that change how the pad looks.
fn draw_notepad_footer(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &NotepadChrome<'_>,
) {
    let l = &chrome.layout;
    let ink = &chrome.ink;
    let m = &theme.metrics;
    let view = chrome.view;
    if l.footer.is_empty() {
        return;
    }

    let button = |scene: &mut Scene, rect: Rect, caption: &str, hit, lit: bool| {
        if rect.is_empty() {
            return;
        }
        let hot = chrome.hover == Some(hit);
        fill_rect_rounded(
            scene,
            rect,
            m.corner_radius,
            if hot {
                ink.caret.with_alpha(0x28)
            } else {
                ink.edge.with_alpha(0x66)
            },
        );
        let Some(shaped) = labels.get(caption) else {
            return;
        };
        draw_text_clipped(
            scene,
            shaped,
            rect,
            rect.x + (rect.width - shaped.width) / 2.0,
            rect.y + (rect.height - shaped.height) / 2.0,
            // A control that cannot do anything — the previous page on the
            // first one — is drawn quiet rather than left out, so the footer
            // keeps its shape as pages come and go.
            if lit { ink.ink } else { ink.faint },
        );
    };

    let last = view.pages.saturating_sub(1);
    button(
        scene,
        l.previous,
        NOTEPAD_PREVIOUS,
        crate::canvas::NotepadHit::Previous,
        view.page > 0,
    );
    button(
        scene,
        l.next,
        NOTEPAD_NEXT,
        crate::canvas::NotepadHit::Next,
        view.page < last,
    );
    button(
        scene,
        l.add,
        NOTEPAD_ADD,
        crate::canvas::NotepadHit::AddPage,
        true,
    );
    button(
        scene,
        l.remove,
        NOTEPAD_REMOVE,
        crate::canvas::NotepadHit::RemovePage,
        view.pages > 1,
    );

    // Which page, in words rather than as a slider: there are never enough
    // pages for a scrollbar to say anything a number does not.
    if let Some(shaped) = labels.get(&view.page_label()) {
        draw_text_clipped(
            scene,
            shaped,
            l.count,
            l.count.x + (l.count.width - shaped.width) / 2.0,
            l.count.y + (l.count.height - shaped.height) / 2.0,
            ink.faint,
        );
    }

    // While the pad has the keyboard, the one surprising thing about this
    // window is that Space types a space rather than playing the song. Said
    // here rather than on the studio's status line, which a backup or a
    // preset overwrites a second later.
    if chrome.caret.is_some()
        && !l.hint.is_empty()
        && let Some(shaped) = labels.get(crate::canvas::NOTEPAD_HINT)
    {
        draw_text_clipped(
            scene,
            shaped,
            l.hint,
            l.hint.x + (l.hint.width - shaped.width) / 2.0,
            l.hint.y + (l.hint.height - shaped.height) / 2.0,
            ink.faint,
        );
    }

    button(
        scene,
        l.size_chip,
        notepad_size_caption(view.size),
        crate::canvas::NotepadHit::Size,
        true,
    );
    button(
        scene,
        l.theme_chip,
        view.theme.label(),
        crate::canvas::NotepadHit::Theme,
        true,
    );
}

/// The footer's four buttons, as the strings the window shapes them under.
///
/// `const`s rather than literals at the call site, because a string drawn
/// from one spelling and shaped from another draws as nothing at all — the
/// rule `Labels` lives by.
pub const NOTEPAD_PREVIOUS: &str = "\u{2039}";
pub const NOTEPAD_NEXT: &str = "\u{203a}";
pub const NOTEPAD_ADD: &str = "+";
pub const NOTEPAD_REMOVE: &str = "\u{2212}";

/// What the size chip says: one letter, because the chip is one letter wide
/// and the three sizes are told apart by the page behind it.
pub fn notepad_size_caption(size: fontelle_types::NotepadSize) -> &'static str {
    match size {
        fontelle_types::NotepadSize::Small => "S",
        fontelle_types::NotepadSize::Medium => "M",
        fontelle_types::NotepadSize::Large => "L",
    }
}

// ----------------------------------------------------------- DisgustingBeat

/// DisgustingBeat's window (`docs/disgusting-beat-plan.md` §7).
///
/// Three things, top to bottom: the **memory**, drawn as a waveform with the
/// read head on it; the **lanes**, each a grid with its curve; and the
/// console. The one idea it exists to teach is that *the slope is the sound*
/// — so the time lane carries a 45° guide at every beat, which is the freeze,
/// and the read-out says what the slope under the cursor is worth as a pitch.
fn draw_disgusting_beat(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &DisgustingBeatChrome<'_>,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let view = chrome.view;
    let layout = &chrome.layout;

    draw_disgusting_beat_canopy(scene, theme, labels, chrome);

    for (index, rect) in layout.lanes.iter().enumerate() {
        let Some(lane) = view.lanes.get(index) else {
            continue;
        };
        if lane.open {
            draw_disgusting_beat_lane(scene, theme, labels, chrome, index, *rect);
        } else {
            // A closed lane is one row: its name, and a dot that says it is
            // off. It costs a row of chrome and no attention.
            fill_rect_rounded(scene, *rect, m.corner_radius, p.panel_header);
            draw_label(scene, labels, lane.kind.label(), *rect, m, p.text_muted);
        }
    }

    // The aside: the scenes, then the tools, then the snap.
    for (index, rect) in layout.scenes.iter().enumerate() {
        let current = index == view.scene;
        let used = view.scene_used.get(index).copied().unwrap_or(false);
        let fill = if current {
            p.accent.with_alpha(0x50)
        } else if used {
            lighten(p.panel_header, 0.06)
        } else {
            p.panel_header
        };
        fill_rect_rounded(scene, *rect, m.corner_radius, fill);
        stroke_rect_rounded(
            scene,
            *rect,
            m.corner_radius,
            1.0,
            if current { p.accent } else { p.border },
        );
        let typing = chrome.renaming == Some(index);
        let caption = if typing {
            // The document is the buffer — every keystroke has already landed
            // — so the chip draws the name it has and adds the caret. A name
            // being typed that is still empty draws as a bare caret rather
            // than as the number, which would look like nothing happened.
            format!(
                "{}\u{2502}",
                view.scene_names.get(index).cloned().unwrap_or_default()
            )
        } else {
            view.scene_label(index)
        };
        if let Some(text) = labels.get(&caption) {
            draw_text_clipped(
                scene,
                text,
                *rect,
                rect.x + (rect.width - text.width) / 2.0,
                rect.y + (rect.height - text.height) / 2.0,
                if current || typing {
                    p.text
                } else {
                    p.text_muted
                },
            );
        }
        if typing {
            stroke_rect_rounded(scene, *rect, m.corner_radius, 1.0, p.accent);
        }
    }
    for (index, rect) in layout.tools.iter().enumerate() {
        let tool = crate::canvas::DisgustingBeatTool::ALL[index];
        draw_disgusting_beat_chip(scene, theme, labels, *rect, tool.label(), tool == view.tool);
    }
    for (index, rect) in layout.snaps.iter().enumerate() {
        let snap = crate::canvas::DisgustingBeatSnap::ALL[index];
        draw_disgusting_beat_chip(scene, theme, labels, *rect, snap.label(), snap == view.snap);
    }
    let reach = crate::canvas::DisgustingBeatZoom::nearest(view.zoom);
    for (index, rect) in layout.zooms.iter().enumerate() {
        let zoom = crate::canvas::DisgustingBeatZoom::ALL[index];
        draw_disgusting_beat_chip(scene, theme, labels, *rect, zoom.label(), zoom == reach);
    }

    draw_disgusting_beat_console(scene, theme, labels, chrome);
    // Last, so it is over the lane it was opened on.
    draw_disgusting_beat_menu(scene, theme, labels, chrome);
}

/// The shape menu on a point: six shapes, and the remove that right-click
/// used to do on its own.
fn draw_disgusting_beat_menu(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &DisgustingBeatChrome<'_>,
) {
    // Drawn over other content: solid, whatever the theme's panels are.
    let solid = theme.palette.solid();
    let p = &solid;
    let m = &theme.metrics;
    let Some(menu) = chrome.view.menu else {
        return;
    };
    let rows = &chrome.layout.menu;
    let Some(first) = rows.first() else {
        return;
    };
    let frame = Rect::new(
        first.x,
        first.y,
        first.width,
        first.height * rows.len() as f32,
    );
    // A shadow under it, because it stands over a grid it must not be read
    // as part of.
    fill_rect_rounded(
        scene,
        Rect::new(frame.x + 2.0, frame.y + 3.0, frame.width, frame.height),
        m.corner_radius,
        p.window.with_alpha(0x90),
    );
    fill_rect_rounded(scene, frame, m.corner_radius, p.panel_header);
    stroke_rect_rounded(scene, frame, m.corner_radius, 1.0, p.accent);
    let current = chrome
        .view
        .lanes
        .get(menu.lane)
        .and_then(|lane| lane.points.get(menu.index))
        .map(|point| point.curve);
    for (row, rect) in rows.iter().enumerate() {
        let word = crate::canvas::disgusting_beat_menu_label(row);
        let live = crate::canvas::disgusting_beat_menu_enabled(chrome.view, menu, row);
        let lit = crate::canvas::disgusting_beat_menu_shape(row).is_some()
            && current == crate::canvas::disgusting_beat_menu_shape(row);
        let hot = live && chrome.hover == Some(crate::canvas::DisgustingBeatHit::MenuRow(row));
        if lit || hot {
            fill_rect_rounded(
                scene,
                Rect::new(
                    rect.x + 2.0,
                    rect.y + 1.0,
                    rect.width - 4.0,
                    rect.height - 2.0,
                ),
                m.corner_radius,
                if lit {
                    p.accent.with_alpha(0x40)
                } else {
                    p.panel.with_alpha(0x80)
                },
            );
        }
        if let Some(text) = labels.get(word) {
            draw_text_clipped(
                scene,
                text,
                *rect,
                rect.x + 8.0,
                rect.y + (rect.height - text.height) / 2.0,
                if !live {
                    // Plainly off rather than quietly doing nothing.
                    p.text_muted.with_alpha(0x60)
                } else if lit || hot {
                    p.text
                } else {
                    p.text_muted
                },
            );
        }
    }
}

/// A chip with its word centred in it.
///
/// `draw_flop_chip` leaves room for a chevron, which is right on a chooser
/// and wrong on a chip that is a *choice* — the first draft used it and the
/// tool bar drew as a row of empty boxes with arrows in them.
fn draw_disgusting_beat_chip(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    rect: Rect,
    word: &str,
    lit: bool,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    if rect.is_empty() {
        return;
    }
    fill_rect_rounded(
        scene,
        rect,
        m.corner_radius,
        if lit {
            p.accent.with_alpha(0x40)
        } else {
            p.panel_header
        },
    );
    stroke_rect_rounded(
        scene,
        rect,
        m.corner_radius,
        1.0,
        if lit { p.accent } else { p.border },
    );
    if let Some(text) = labels.get(word) {
        draw_text_clipped(
            scene,
            text,
            rect,
            rect.x + (rect.width - text.width) / 2.0,
            rect.y + (rect.height - text.height) / 2.0,
            if lit { p.text } else { p.text_muted },
        );
    }
}

/// The console: every parameter, as a caption over a knob or a chip.
///
/// A chooser is a **chip that steps**, not a menu: none of them has more than
/// five positions, and a menu would be two gestures where one will do.
fn draw_disgusting_beat_console(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &DisgustingBeatChrome<'_>,
) {
    let p = &theme.palette;
    let view = chrome.view;
    let config = fontelle_types::EffectConfig::DisgustingBeat(view.config);
    let specs = config.specs();
    for (index, rect) in chrome.layout.controls.iter().enumerate() {
        let Some(spec) = specs.get(index) else {
            continue;
        };
        let value = config.get(spec.id).unwrap_or(spec.default);
        let hot = chrome.hover == Some(crate::canvas::DisgustingBeatHit::Control(index));
        // Tall enough for a descender: at fourteen the "y" of "Quality"
        // and the "y" of "Sync" were clipped off.
        let caption = Rect::new(rect.x, rect.y, rect.width, 17.0);
        if let Some(text) = labels.get(spec.name) {
            draw_text_clipped(
                scene,
                text,
                caption,
                caption.x + (caption.width - text.width) / 2.0,
                caption.y,
                if hot { p.text } else { p.text_muted },
            );
        }
        let body = Rect::new(rect.x, rect.y + 19.0, rect.width, rect.height - 19.0);
        match spec.taper {
            // A chooser says which position it is on, in the position's own
            // word — a read-out of "2.00" is a control nobody can set on
            // purpose, which is what a compressor's detection mode looked
            // like the first time it had a window.
            fontelle_types::Taper::Stepped(_) if !spec.positions.is_empty() => {
                let at = (value - spec.min).round().max(0.0) as usize;
                let word = spec.positions.get(at).copied().unwrap_or("");
                draw_disgusting_beat_chip(scene, theme, labels, body, word, hot);
            }
            _ => {
                let knob = Rect::new(body.x + (body.width - 32.0) / 2.0, body.y, 32.0, 32.0);
                draw_flop_knob(
                    scene,
                    theme,
                    knob,
                    spec.normalise(value),
                    hot,
                    false,
                    false,
                    None,
                );
                let read_out = Rect::new(rect.x, body.y + 34.0, rect.width, 16.0);
                let caption = crate::canvas::display_of(spec, value);
                if let Some(text) = labels.get(&caption) {
                    draw_text_clipped(
                        scene,
                        text,
                        read_out,
                        read_out.x + (read_out.width - text.width) / 2.0,
                        read_out.y,
                        p.text_muted,
                    );
                }
            }
        }
    }
}

/// The memory: what the curves have to grab from.
///
/// Peak and RMS in two tones, oldest on the left, with the read head on it.
/// A hold's head stops dead on the sample it froze and a reverse runs
/// backwards over the picture, which is the thing nobody has to be told twice.
fn draw_disgusting_beat_canopy(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &DisgustingBeatChrome<'_>,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let area = chrome.layout.canopy;
    if area.is_empty() {
        return;
    }
    fill_rect_rounded(scene, area, m.corner_radius, p.window.with_alpha(0xc0));
    stroke_rect_rounded(scene, area, m.corner_radius, 1.0, p.border);

    let view = chrome.view;
    let middle = area.y + area.height / 2.0;
    let buckets = &view.memory;
    if !buckets.is_empty() {
        let step = area.width / buckets.len() as f32;
        for (index, (peak, rms)) in buckets.iter().enumerate() {
            let x = area.x + index as f32 * step;
            let peak_h = (peak.clamp(0.0, 1.0) * area.height * 0.46).max(0.5);
            let rms_h = (rms.clamp(0.0, 1.0) * area.height * 0.46).max(0.5);
            fill_rect(
                scene,
                Rect::new(x, middle - peak_h, step.max(1.0), peak_h * 2.0),
                p.accent.with_alpha(0x40),
            );
            fill_rect(
                scene,
                Rect::new(x, middle - rms_h, step.max(1.0), rms_h * 2.0),
                p.accent.with_alpha(0x90),
            );
        }
    }

    // **Where it has read.** One number per bucket says how far behind the
    // write head the read was when that bucket was written, so lighting the
    // column it names paints the memory with the curve's own history: a
    // freeze burns one column, a stutter burns three, a reverse burns a
    // swath, and a wire lights everything it has played, brightest at now
    // because a newer moment burns over an older one. The head below says
    // where the sound is coming from *now*; this says what it has been doing,
    // which is the picture this kind of plugin has never shown anybody.
    let trail = &view.trail;
    if !trail.is_empty() && !buckets.is_empty() {
        let columns = buckets.len();
        let step = area.width / columns as f32;
        let mut heat = vec![0.0f32; columns];
        // Only the part of the ring that has actually been written: a fresh
        // insert's trail is all zeros, and drawing that would light the whole
        // canopy over a memory holding nothing.
        let written = ((view.filled_seconds / fontelle_types::DISGUSTING_BEAT_MEMORY_SECONDS)
            .clamp(0.0, 1.0)
            * columns as f32) as usize;
        let from = columns.saturating_sub(written);
        for (moment, behind) in trail.iter().enumerate().skip(from) {
            let column = moment as f32 - behind.max(0.0);
            if column < 0.0 {
                continue;
            }
            let column = (column as usize).min(columns - 1);
            // Newer moments burn brighter, so a curve that has just changed
            // reads over the one before it.
            let age = (moment - from) as f32 / written.max(1) as f32;
            heat[column] = heat[column].max(age);
        }
        for (column, weight) in heat.iter().enumerate() {
            if *weight <= 0.0 {
                continue;
            }
            let alpha = (*weight * 110.0) as u8;
            fill_rect(
                scene,
                Rect::new(
                    area.x + column as f32 * step,
                    area.y,
                    step.max(1.0),
                    area.height,
                ),
                p.playhead.with_alpha(alpha),
            );
        }
    }

    // The read head, where it is now, on the same axis the trail is drawn
    // against (`canvas::canopy_head`).
    let head_x = area.x + crate::canvas::canopy_head(view) * area.width;
    fill_rect(
        scene,
        Rect::new(head_x - 1.0, area.y, 2.0, area.height),
        p.playhead,
    );

    let caption = format!(
        "memory {:.1}s  \u{b7}  {}",
        view.filled_seconds,
        if view.clamped {
            "at the end of what it has".to_string()
        } else {
            view.rate_caption()
        }
    );
    if let Some(text) = labels.get(&caption) {
        draw_text_clipped(
            scene,
            text,
            area,
            area.x + m.panel_padding,
            area.y + m.panel_padding * 0.5,
            p.text_muted,
        );
    }

    // And the one written rule the window has: what the pointer is on,
    // beside the picture rather than in a manual. Over a lane there is no
    // rule to give — the grid *is* the explanation — so what it says instead
    // is what the thing under the hand is **worth**, which is the number
    // somebody drawing is aiming at.
    let said = chrome
        .hover
        .and_then(|hit| crate::canvas::disgusting_beat_tip(view, hit))
        .map(str::to_string)
        .or_else(|| {
            chrome
                .hover
                .and_then(|hit| crate::canvas::disgusting_beat_readout(view, hit))
        });
    if let Some(said) = said
        && let Some(text) = labels.get(&said)
    {
        draw_text_clipped(
            scene,
            text,
            area,
            area.right() - m.panel_padding - text.width,
            area.y + m.panel_padding * 0.5,
            p.text,
        );
    }
}

/// One lane's grid, its curve, and its handles.
fn draw_disgusting_beat_lane(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    chrome: &DisgustingBeatChrome<'_>,
    index: usize,
    area: Rect,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let view = chrome.view;
    let Some(lane) = view.lanes.get(index) else {
        return;
    };
    fill_rect_rounded(scene, area, m.corner_radius, p.window.with_alpha(0xb0));
    stroke_rect_rounded(scene, area, m.corner_radius, 1.0, p.border);
    // Everything that plots a *value* uses the inset area, or the grid, the
    // zero line and the curve would each be drawn against a different top.
    let plot = crate::canvas::plot_area(area);

    let beats = lane.length.beats(view.bar) * view.config.rate.stretch();

    // The beat grid, and the snap under it.
    if let Some(per_beat) = view.snap.per_beat() {
        let divisions = (per_beat * beats).round().max(1.0) as usize;
        for step in 1..divisions {
            let x = plot.x + plot.width * step as f32 / divisions as f32;
            fill_rect(
                scene,
                Rect::new(x, area.y, 1.0, area.height),
                p.border.with_alpha(0x30),
            );
        }
    }
    for beat in 1..beats.round().max(1.0) as usize {
        let x = plot.x + plot.width * beat as f32 / beats as f32;
        fill_rect(
            scene,
            Rect::new(x, area.y, 1.0, area.height),
            p.border.with_alpha(0x80),
        );
    }

    // The lane's own neutral line: zero offset, unity, centre.
    let (_, zero_y) = crate::canvas::point_position(view, lane, area, 0.0, lane.kind.neutral());
    fill_rect(
        scene,
        Rect::new(plot.x, zero_y, plot.width, 1.0),
        p.text_muted.with_alpha(0x60),
    );

    // **The freeze guides**, on the time lane only. Faint 45° lines starting
    // at every beat: trace one and the sound stops. This is the whole of what
    // the window has to teach, and it is drawn rather than written down.
    if lane.kind == fontelle_types::DisgustingBeatLaneKind::Time {
        let slope = crate::canvas::freeze_slope(view, area);
        let beats_count = beats.round().max(1.0) as usize;
        for beat in 0..beats_count {
            let x0 = plot.x + plot.width * beat as f32 / beats as f32;
            let run = plot.width - (x0 - plot.x);
            let y1 = (zero_y + run * slope).min(plot.bottom());
            let x1 = x0 + (y1 - zero_y) / slope.max(1e-6);
            stroke_polyline(
                scene,
                &[(x0, zero_y), (x1, y1)],
                area,
                1.0,
                p.accent.with_alpha(0x50),
            );
        }
    }

    // The curve, sampled through the **same** function the audio thread
    // reads: a picture drawn by a second evaluator is a picture that can
    // disagree with the sound.
    //
    // Sampled **at every point's own phase as well as across the lane**, and
    // that is not tidiness: an instant — two points at one phase, or a
    // stepped one — is a vertical, and a curve sampled only on a uniform grid
    // draws one as whatever diagonal falls between two samples. A jump you
    // drew has to look like a jump.
    let steps = (plot.width as usize).clamp(2, 512);
    let mut phases: Vec<f64> = Vec::with_capacity(steps + lane.points.len() * 2 + 2);
    for step in 0..=steps {
        phases.push(step as f64 / steps as f64);
    }
    for point in &lane.points {
        // Just before it (the value arriving) and at it (the value leaving).
        phases.push((point.at - 1e-9).max(0.0));
        phases.push(point.at);
    }
    phases.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut points = Vec::with_capacity(phases.len());
    for phase in phases {
        let value = fontelle_types::curve_at(&lane.points, phase, lane.kind.neutral());
        let (x, y) = crate::canvas::point_position(view, lane, area, phase, value);
        points.push((x, y));
    }
    stroke_polyline(scene, &points, area, 2.0, p.accent);

    // **The seam**, when the lane comes round to a different value from the
    // one it ended on. It is a real jump — the one place a lane is allowed
    // one — and drawing it is the difference between a curve that looks
    // finished and a curve that is hiding its loudest moment at the edge of
    // the box.
    let ends = fontelle_types::curve_at(&lane.points, 1.0 - 1e-9, lane.kind.neutral());
    let begins = fontelle_types::curve_at(&lane.points, 0.0, lane.kind.neutral());
    if (ends - begins).abs() > 1e-9 {
        let (_, from_y) = crate::canvas::point_position(view, lane, area, 1.0, ends);
        let (_, to_y) = crate::canvas::point_position(view, lane, area, 1.0, begins);
        // **Dashed, and held off the frame.** A solid line on the border is
        // the border, and a solid line anywhere is another segment — this is
        // neither: it is the one jump a lane is allowed, and it wants to read
        // as a seam rather than as something drawn.
        let x = plot.right() - 4.0;
        let (top, bottom) = (from_y.min(to_y), from_y.max(to_y));
        let mut y = top;
        while y < bottom {
            let end = (y + 5.0).min(bottom);
            stroke_polyline(
                scene,
                &[(x, y), (x, end)],
                area,
                2.0,
                p.accent.with_alpha(0xc0),
            );
            y = end + 4.0;
        }
    }

    // **The grips**, one halfway along every segment that has anywhere to
    // bend to. Drawn hollow so a grip is never mistaken for a point, and
    // drawn at all because a gesture nobody can see is a gesture nobody has.
    //
    // Only with the points tool, because only then can one be grabbed: a
    // point is part of the curve's shape and belongs in the picture whatever
    // the hand is holding, and a grip is a control and does not.
    let grips = if view.tool == crate::canvas::DisgustingBeatTool::Points {
        lane.points.len()
    } else {
        0
    };
    for carrier in 0..grips {
        let Some((x, y)) = crate::canvas::bend_handle(view, lane, area, carrier) else {
            continue;
        };
        let hot = chrome.hover
            == Some(crate::canvas::DisgustingBeatHit::Bend {
                lane: index,
                carrier,
            });
        let bent = lane
            .points
            .get(carrier)
            .is_some_and(|point| point.tension.abs() > 1e-6);
        let r = if hot { 4.5 } else { 3.0 };
        let colour = if hot { p.text } else { p.accent };
        if bent || hot {
            fill_rect_rounded(scene, Rect::new(x - r, y - r, r * 2.0, r * 2.0), r, colour);
        } else {
            stroke_rect_rounded(
                scene,
                Rect::new(x - r, y - r, r * 2.0, r * 2.0),
                r,
                1.5,
                colour.with_alpha(0xa0),
            );
        }
    }

    // The handles.
    for (point_index, point) in lane.points.iter().enumerate() {
        let (x, y) = crate::canvas::point_position(view, lane, area, point.at, point.value);
        let hot = chrome.hover
            == Some(crate::canvas::DisgustingBeatHit::Point {
                lane: index,
                index: point_index,
            });
        let r = if hot { 5.0 } else { 3.5 };
        fill_rect_rounded(
            scene,
            Rect::new(x - r, y - r, r * 2.0, r * 2.0),
            r,
            if hot { p.text } else { p.accent },
        );
    }

    // The playhead, where the song is round this lane.
    let head = plot.x + view.phase.clamp(0.0, 1.0) * plot.width;
    fill_rect(
        scene,
        Rect::new(head, area.y, 1.0, area.height),
        p.playhead.with_alpha(0xc0),
    );

    // And the lane's header: its name, how long it is, and the word that
    // puts it back to neutral. The header is the only row of a lane that is
    // not the picture, so it is the only place these can go.
    draw_label(
        scene,
        labels,
        lane.kind.label(),
        Rect::new(area.x, area.y, area.width, 18.0),
        m,
        p.text_muted,
    );
    draw_disgusting_beat_chip(
        scene,
        theme,
        labels,
        crate::canvas::lane_length_rect(area),
        lane.length.label(),
        chrome.hover == Some(crate::canvas::DisgustingBeatHit::LaneLength { lane: index }),
    );
    draw_disgusting_beat_chip(
        scene,
        theme,
        labels,
        crate::canvas::lane_clear_rect(area),
        "clear",
        chrome.hover == Some(crate::canvas::DisgustingBeatHit::LaneClear { lane: index }),
    );
}

/// A guide clip, scaled into `rect` with its corners rounded and a hairline
/// round it; the panel colour while it has not decoded.
fn draw_guide_clip(
    scene: &mut Scene,
    rect: Rect,
    image: Option<&vello::peniko::ImageData>,
    p: &crate::theme::Palette,
) {
    if rect.is_empty() {
        return;
    }
    let shape = RoundedRect::new(
        rect.x as f64,
        rect.y as f64,
        rect.right() as f64,
        rect.bottom() as f64,
        6.0,
    );
    match image.filter(|i| i.width > 0 && i.height > 0) {
        Some(image) => {
            let brush = vello::peniko::ImageBrush {
                image: image.clone(),
                sampler: vello::peniko::ImageSampler::new()
                    .with_quality(vello::peniko::ImageQuality::High),
            };
            let transform = Affine::translate((rect.x as f64, rect.y as f64))
                * Affine::scale_non_uniform(
                    rect.width as f64 / image.width as f64,
                    rect.height as f64 / image.height as f64,
                );
            scene.fill(
                Fill::NonZero,
                Affine::IDENTITY,
                &brush,
                Some(transform),
                &shape,
            );
        }
        None => scene.fill(
            Fill::NonZero,
            Affine::IDENTITY,
            p.panel.to_peniko(),
            None,
            &shape,
        ),
    }
    scene.stroke(
        &Stroke::new(1.0),
        Affine::IDENTITY,
        p.border.to_peniko(),
        None,
        &shape,
    );
}
