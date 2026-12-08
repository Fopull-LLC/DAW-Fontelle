//! The keymap: what each shortcut is bound to, and the means to change it.
//!
//! > *"could you make these keybinds in the ? tab completely configurable so
//! > users can cleanly click on one they don't like, then input the new
//! > binding they want ... it waits for the release to see your combination
//! > basically."*
//!
//! TDD §16.5 always said every keybind is remappable and the window shipped
//! with every one of them as a literal in a `match`. This is the map those
//! literals become. Three parts, all pure:
//!
//! - A [`Chord`]: modifiers and one key, with a text form (`Ctrl+Shift+Z`)
//!   because the map is kept in the settings file as text and drawn on the
//!   shortcuts page as text — one spelling, both ways.
//! - An [`Action`] for every command a key can mean, and the [`Keymap`] from
//!   chords to actions. The window asks the map what a key means
//!   (`action`) and then does that, instead of asking what the key *is*.
//!   Contexts keep the studio's letters out of an editor window and let one
//!   key mean two things in two places that never listen at once.
//! - A [`Rebind`] listener: the page's "press the new shortcut". It commits
//!   on the **release** of the key, with the modifiers that were down at the
//!   press or the release, so Ctrl-then-X is Ctrl+X whichever finger lifts
//!   first — and a modifier on its own is never a chord.
//!
//! What is deliberately not here: the arrow-key family (four directions by
//! four modifier sets, one meaning — a table, not a list of bindings), Esc
//! (the one key every prompt and page relies on to be itself), Enter in
//! lists, and everything typed into a text field. Those stay fixed and the
//! page says so by listing them without a chip you can press.

/// A key on its own, without its modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChordKey {
    /// A character key, as the keyboard reports it. Letters are kept in
    /// lower case; the shift is the chord's.
    Char(char),
    Space,
    Tab,
    Enter,
    Delete,
    Backspace,
    Home,
    End,
    Insert,
    PageUp,
    PageDown,
    /// F1 to F24.
    F(u8),
}

impl ChordKey {
    fn label(self) -> String {
        match self {
            Self::Char(c) => c.to_uppercase().to_string(),
            Self::Space => "Space".to_string(),
            Self::Tab => "Tab".to_string(),
            Self::Enter => "Enter".to_string(),
            Self::Delete => "Delete".to_string(),
            Self::Backspace => "Backspace".to_string(),
            Self::Home => "Home".to_string(),
            Self::End => "End".to_string(),
            Self::Insert => "Insert".to_string(),
            Self::PageUp => "PageUp".to_string(),
            Self::PageDown => "PageDown".to_string(),
            Self::F(n) => format!("F{n}"),
        }
    }

    fn parse(text: &str) -> Option<Self> {
        let mut chars = text.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Some(Self::Char(c.to_lowercase().next().unwrap_or(c)));
        }
        Some(match text.to_ascii_lowercase().as_str() {
            "space" => Self::Space,
            "tab" => Self::Tab,
            "enter" | "return" => Self::Enter,
            "delete" | "del" => Self::Delete,
            "backspace" => Self::Backspace,
            "home" => Self::Home,
            "end" => Self::End,
            "insert" => Self::Insert,
            "pageup" => Self::PageUp,
            "pagedown" => Self::PageDown,
            // The arrows are a fixed family (`WindowApp::arrow`) answered
            // before the map is asked, and Esc is every prompt's own: neither
            // is a chord, so neither reads as one.
            other => {
                let n: u8 = other.strip_prefix('f')?.parse().ok()?;
                if !(1..=24).contains(&n) {
                    return None;
                }
                Self::F(n)
            }
        })
    }

    /// The key a keyboard event carries, or `None` for one that cannot be
    /// part of a chord on its own — a modifier, a dead key, a media key.
    pub fn of(key: &winit::keyboard::Key) -> Option<Self> {
        use winit::keyboard::{Key, NamedKey};
        Some(match key {
            Key::Character(text) => {
                let mut chars = text.chars();
                let c = chars.next()?;
                if chars.next().is_some() {
                    return None;
                }
                Self::Char(c.to_lowercase().next().unwrap_or(c))
            }
            Key::Named(named) => match named {
                NamedKey::Space => Self::Space,
                NamedKey::Tab => Self::Tab,
                NamedKey::Enter => Self::Enter,
                NamedKey::Delete => Self::Delete,
                NamedKey::Backspace => Self::Backspace,
                NamedKey::Home => Self::Home,
                NamedKey::End => Self::End,
                NamedKey::Insert => Self::Insert,
                NamedKey::PageUp => Self::PageUp,
                NamedKey::PageDown => Self::PageDown,
                NamedKey::F1 => Self::F(1),
                NamedKey::F2 => Self::F(2),
                NamedKey::F3 => Self::F(3),
                NamedKey::F4 => Self::F(4),
                NamedKey::F5 => Self::F(5),
                NamedKey::F6 => Self::F(6),
                NamedKey::F7 => Self::F(7),
                NamedKey::F8 => Self::F(8),
                NamedKey::F9 => Self::F(9),
                NamedKey::F10 => Self::F(10),
                NamedKey::F11 => Self::F(11),
                NamedKey::F12 => Self::F(12),
                _ => return None,
            },
            _ => return None,
        })
    }
}

/// One shortcut: a key and the modifiers held with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Chord {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: ChordKey,
}

impl Chord {
    /// A chord: the key that was pressed — **without** its modifiers, so
    /// Shift+1 is `1` with shift and not `!` — and the modifiers held.
    pub fn new(ctrl: bool, shift: bool, alt: bool, key: ChordKey) -> Self {
        Self {
            ctrl,
            shift,
            alt,
            key,
        }
    }

    /// `Ctrl+Shift+Z` — modifiers in a fixed order, then the key.
    pub fn label(&self) -> String {
        let mut out = String::new();
        if self.ctrl {
            out.push_str("Ctrl+");
        }
        if self.shift {
            out.push_str("Shift+");
        }
        if self.alt {
            out.push_str("Alt+");
        }
        out.push_str(&self.key.label());
        out
    }

    /// The chord `text` spells, in any case and with any spacing, or `None`
    /// for text that does not spell one. The key is the last `+`-separated
    /// part; a `+` on its own at the end is the `+` key.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        // Split on `+`, but a trailing `+` is the key itself ("Shift++", "+").
        let (mods, key) = match text.rsplit_once('+') {
            Some((mods, "")) => match mods.strip_suffix('+') {
                // "Shift++" -> mods "Shift", key "+"
                Some(mods) => (mods, "+"),
                // "+" alone
                None if mods.is_empty() => ("", "+"),
                None => return None,
            },
            Some((mods, key)) => (mods, key),
            None => ("", text),
        };
        let (mut ctrl, mut shift, mut alt) = (false, false, false);
        for part in mods.split('+') {
            match part.trim().to_ascii_lowercase().as_str() {
                "" => {}
                "ctrl" | "control" => ctrl = true,
                "shift" => shift = true,
                "alt" => alt = true,
                _ => return None,
            }
        }
        let key = ChordKey::parse(key.trim())?;
        Some(Self::new(ctrl, shift, alt, key))
    }
}

/// Where a key is pressed, which decides which bindings can hear it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Context {
    /// Everywhere: the studio and every editor window.
    Global,
    /// The studio window's own panels.
    Studio,
    /// A floating editor window.
    Editor,
    /// While a note is being drawn in the piano roll — the button still
    /// down. Its own place, so S can place a point of the note's path
    /// (`docs/note-paths-plan.md`) without taking the snap from the studio.
    Drawing,
}

impl Context {
    /// Whether a binding in `self` and one in `other` could both hear one
    /// key press — which is what makes sharing a chord a conflict.
    pub fn overlaps(self, other: Self) -> bool {
        self == other || self == Self::Global || other == Self::Global
    }
}

/// Every command a key can be bound to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    // --- transport ---
    Play,
    Stop,
    Metronome,
    /// Recording on or off. On, it arms with whatever was last chosen —
    /// audio, notes or automation — rather than asking, which the record
    /// button still does.
    Record,
    /// Legato with notes selected, song/clip mode without — one key, and
    /// the selection decides. See `WindowApp::legato_or_play_mode`.
    LegatoOrPlayMode,
    // --- project ---
    Save,
    Undo,
    Redo,
    ExportWav,
    ExportMidi,
    Help,
    // --- panels and views ---
    ShowRoll,
    ShowMixer,
    RackTab,
    SwapSplit,
    ToggleTimeline,
    ToolsPanel,
    Search,
    ZoomIn,
    ZoomOut,
    // --- tools ---
    DrawTool,
    PaintTool,
    SelectTool,
    DeleteTool,
    SliceTool,
    /// Stretch on the arrangement. Was "snap or stretch" — S in the roll
    /// is the slide's now, and the roll's snap is [`RollSnap`](Self::RollSnap).
    Stretch,
    /// The snap grid of the panel being worked on, cycled — the roll's or
    /// the arrangement's. The id stays `roll-snap`: it is permanent.
    RollSnap,
    // No `Slide`: the `A` key that marked FL slide notes went with them —
    // *"triangle notes should not exist."* A settings file that rebound it
    // reads back with the line passed over (`with_overrides`).
    LaneProperty,
    Ghosts,
    /// The roll's smart-chord strip on a placed note, on or off.
    SmartChords,
    /// Keep notes to the song's key, or let them go out of it (the latched
    /// form of holding Alt).
    ScaleLock,
    /// The roll pages with the playhead while the song plays, or holds
    /// still (`RollControl::Follow`).
    FollowPlayhead,
    // --- editing ---
    SelectAll,
    Copy,
    Cut,
    Paste,
    Duplicate,
    /// Cut every selected clip at the marker — the blue mark play returns
    /// to — the blade's cut, from the keyboard. *"make ctrl b split my
    /// selection at ... where the blue marker where the play marker returns
    /// to is."*
    SplitAtMarker,
    DeleteSelection,
    MuteClips,
    // --- mixer ---
    MuteTrack,
    SoloTrack,
    // --- editor windows ---
    RemoveBand,
    // --- drawing a note ---
    /// Fix a point of the note's path where the pointer is.
    PathPoint,
    /// Take the last point of the path back.
    PathPointBack,
    /// Open the inline lyric field on the selected notes (a vocal track):
    /// one note's word, or a whole line over several.
    EditLyric,
    /// The pitch pen on a vocal roll: draw the pitch line over the notes.
    PitchPen,
    /// Smooth the drawn pitch over the selected notes (or the time
    /// selection, or the whole part).
    SmoothPitch,
    /// Move the drawn pitch's held stretches onto the song's scale.
    SnapPitch,
    /// Back to the pitch the notes make.
    ResetPitch,
    /// The note menu (vibrato, glide, phonemes, options), at the selected
    /// note.
    NoteMenu,
    // --- Analyze Musically (docs/analyze-musically-plan.md §3.5) ---
    /// Open Analyze Musically on the selected audio clip.
    AnalyzeClip,
    /// In its window: copy the selected notes (all, with none selected) for
    /// any piano roll.
    AnalyzeCopyNotes,
    /// In its window: copy the scale, as words.
    AnalyzeCopyScale,
    /// In its window: select every note.
    AnalyzeSelectAll,
    /// In its window: the waveform or the pitch picture behind the notes.
    AnalyzeSpectrogram,
    /// In its window: the chord lane shown or hidden.
    AnalyzeChordLane,
    /// Paste notes where they were heard in the song — what Analyze copied
    /// lines up under its audio.
    PasteAtOrigin,
    /// In its window: play the selected notes (or the region), once.
    AnalyzePlaySelection,
    /// In its window: hear the original or the edits (A/B).
    AnalyzeAb,
    /// In its window: render the edits into the clip.
    AnalyzeRender,
    /// In its window: snap the selected notes to the nearest note.
    AnalyzeSnap,
    /// In its window: flatten the selected notes' drift, or put it back.
    AnalyzeFlatten,
    /// In its window: the selected notes' vibrato, as sung, half, none.
    AnalyzeVibrato,
    /// In its window: the Select and Move tools.
    AnalyzeSelectTool,
    AnalyzeMoveTool,
    /// In its window: the lane on the selection (notes or a span), and on
    /// all of it.
    AnalyzeZoomSelection,
    AnalyzeZoomAll,
    /// In its window: the Clean page's Noise tool and the Slice page's
    /// Marker tool.
    AnalyzeNoiseTool,
    AnalyzeMarkerTool,
    /// The Voicebanks page — installed singers and Find singers — from
    /// anywhere, a vocal track in the roll or not.
    Voicebanks,
    /// The roll's Quantize at its dialog's settings, on the selected notes
    /// or every note of the clip — FL's quick quantize (Ty, 2026-10-20).
    Quantize,
    /// Touching notes on a key joined into one (FL's Glue).
    Glue,
    /// The notes chopped by the roll's snap (FL's Quick chop).
    QuickChop,
    /// Starts onto the snap at full strength, the ends left alone (FL's Shift+Q).
    QuantizeStarts,
    /// The last roll tool again, at its settings, on what is chosen now.
    RepeatTool,
    /// The Arpeggiate dialog (FL's Alt+A).
    OpenArpeggiate,
    /// The Chop dialog (FL's Alt+U).
    OpenChop,
    /// The Lengths dialog (FL's Articulate, Alt+L).
    OpenLengths,
    /// The Flip dialog (FL's Alt+Y).
    OpenFlip,
    /// The Flam dialog (FL's Alt+F).
    OpenFlam,
    /// The Thin out dialog (FL's Claw machine, Alt+W).
    OpenThinOut,
    /// The Levels dialog (FL's Scale levels, Alt+X).
    OpenLevels,
    /// The window full screen, or back (Ty, 2026-10-20: *"add f11 to
    /// toggle fullscreen"*).
    Fullscreen,
}

impl Action {
    pub const ALL: [Self; 84] = [
        Self::Play,
        Self::Stop,
        Self::Metronome,
        Self::Record,
        Self::LegatoOrPlayMode,
        Self::Save,
        Self::Undo,
        Self::Redo,
        Self::ExportWav,
        Self::ExportMidi,
        Self::Help,
        Self::ShowRoll,
        Self::ShowMixer,
        Self::RackTab,
        Self::SwapSplit,
        Self::ToggleTimeline,
        Self::ToolsPanel,
        Self::Search,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::DrawTool,
        Self::PaintTool,
        Self::SelectTool,
        Self::DeleteTool,
        Self::SliceTool,
        Self::Stretch,
        Self::RollSnap,
        Self::LaneProperty,
        Self::Ghosts,
        Self::SmartChords,
        Self::ScaleLock,
        Self::FollowPlayhead,
        Self::SelectAll,
        Self::Copy,
        Self::Cut,
        Self::Paste,
        Self::Duplicate,
        Self::SplitAtMarker,
        Self::DeleteSelection,
        Self::MuteClips,
        Self::MuteTrack,
        Self::SoloTrack,
        Self::RemoveBand,
        Self::PathPoint,
        Self::PathPointBack,
        Self::EditLyric,
        Self::PitchPen,
        Self::SmoothPitch,
        Self::SnapPitch,
        Self::ResetPitch,
        Self::NoteMenu,
        Self::AnalyzeClip,
        Self::AnalyzeCopyNotes,
        Self::AnalyzeCopyScale,
        Self::AnalyzeSelectAll,
        Self::AnalyzeSpectrogram,
        Self::AnalyzeChordLane,
        Self::PasteAtOrigin,
        Self::AnalyzePlaySelection,
        Self::AnalyzeAb,
        Self::AnalyzeRender,
        Self::AnalyzeSnap,
        Self::AnalyzeFlatten,
        Self::AnalyzeVibrato,
        Self::AnalyzeSelectTool,
        Self::AnalyzeMoveTool,
        Self::AnalyzeZoomSelection,
        Self::AnalyzeZoomAll,
        Self::AnalyzeNoiseTool,
        Self::AnalyzeMarkerTool,
        Self::Voicebanks,
        Self::Quantize,
        Self::Glue,
        Self::QuickChop,
        Self::QuantizeStarts,
        Self::RepeatTool,
        Self::OpenArpeggiate,
        Self::OpenChop,
        Self::OpenLengths,
        Self::OpenFlip,
        Self::OpenFlam,
        Self::OpenThinOut,
        Self::OpenLevels,
        Self::Fullscreen,
    ];

    /// The name the settings file knows this by. **Never renamed**: a file
    /// written under one name must read back under it (INVARIANT 7's rule
    /// for parameter addresses, applied to a key).
    pub fn id(self) -> &'static str {
        match self {
            Self::Play => "play",
            Self::Stop => "stop",
            Self::Metronome => "metronome",
            Self::Record => "record",
            Self::LegatoOrPlayMode => "legato-or-play-mode",
            Self::Save => "save",
            Self::Undo => "undo",
            Self::Redo => "redo",
            Self::ExportWav => "export-wav",
            Self::ExportMidi => "export-midi",
            Self::Help => "help",
            Self::ShowRoll => "show-roll",
            Self::ShowMixer => "show-mixer",
            Self::RackTab => "rack-tab",
            Self::SwapSplit => "swap-split",
            Self::ToggleTimeline => "toggle-timeline",
            Self::ToolsPanel => "tools-panel",
            Self::Search => "search",
            Self::ZoomIn => "zoom-in",
            Self::ZoomOut => "zoom-out",
            Self::DrawTool => "draw-tool",
            Self::PaintTool => "paint-tool",
            Self::SelectTool => "select-tool",
            Self::DeleteTool => "delete-tool",
            Self::SliceTool => "slice-tool",
            // The old name, kept: a rebinding saved under it must read back.
            Self::Stretch => "snap-or-stretch",
            Self::RollSnap => "roll-snap",
            Self::LaneProperty => "lane-property",
            Self::Ghosts => "ghosts",
            Self::SmartChords => "smart-chords",
            Self::ScaleLock => "scale-lock",
            Self::FollowPlayhead => "follow-playhead",
            Self::SelectAll => "select-all",
            Self::Copy => "copy",
            Self::Cut => "cut",
            Self::Paste => "paste",
            Self::Duplicate => "duplicate",
            Self::SplitAtMarker => "split-at-marker",
            Self::DeleteSelection => "delete-selection",
            Self::MuteClips => "mute-clips",
            Self::MuteTrack => "mute-track",
            Self::SoloTrack => "solo-track",
            Self::RemoveBand => "remove-band",
            Self::PathPoint => "path-point",
            Self::PathPointBack => "path-point-back",
            Self::EditLyric => "edit-lyric",
            Self::PitchPen => "pitch-pen",
            Self::SmoothPitch => "smooth-pitch",
            Self::SnapPitch => "snap-pitch-to-scale",
            Self::ResetPitch => "reset-pitch",
            Self::NoteMenu => "note-menu",
            Self::AnalyzeClip => "analyze-clip",
            Self::AnalyzeCopyNotes => "analyze-copy-notes",
            Self::AnalyzeCopyScale => "analyze-copy-scale",
            Self::AnalyzeSelectAll => "analyze-select-all",
            Self::AnalyzeSpectrogram => "analyze-spectrogram",
            Self::AnalyzeChordLane => "analyze-chord-lane",
            Self::PasteAtOrigin => "paste-at-original-position",
            Self::AnalyzePlaySelection => "analyze-play-selection",
            Self::AnalyzeAb => "analyze-ab",
            Self::AnalyzeRender => "analyze-render",
            Self::AnalyzeSnap => "analyze-snap",
            Self::AnalyzeFlatten => "analyze-flatten",
            Self::AnalyzeVibrato => "analyze-vibrato",
            Self::AnalyzeSelectTool => "analyze-select-tool",
            Self::AnalyzeMoveTool => "analyze-move-tool",
            Self::AnalyzeZoomSelection => "analyze-zoom-selection",
            Self::AnalyzeZoomAll => "analyze-zoom-all",
            Self::AnalyzeNoiseTool => "analyze-noise-tool",
            Self::AnalyzeMarkerTool => "analyze-marker-tool",
            Self::Voicebanks => "voicebanks",
            Self::Quantize => "quantize",
            Self::Glue => "glue",
            Self::QuickChop => "quick-chop",
            Self::QuantizeStarts => "quantize-starts",
            Self::RepeatTool => "repeat-tool",
            Self::OpenArpeggiate => "tool-arpeggiate",
            Self::OpenChop => "tool-chop",
            Self::OpenLengths => "tool-lengths",
            Self::OpenFlip => "tool-flip",
            Self::OpenFlam => "tool-flam",
            Self::OpenThinOut => "tool-thin-out",
            Self::OpenLevels => "tool-levels",
            Self::Fullscreen => "fullscreen",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.id() == id)
    }

    /// What it does, in a person's words — the shortcuts page's right-hand
    /// column.
    pub fn does(self) -> &'static str {
        match self {
            Self::Play => "Play from the marker; again to stop and come back to it",
            Self::Stop => "Stop, and go to the start of the song",
            Self::Metronome => "Metronome on or off",
            Self::Record => "Recording on or off, as last chosen",
            Self::LegatoOrPlayMode => "Legato on the selected notes; Song or Clip mode with none",
            Self::Save => "Save",
            Self::Undo => "Undo",
            Self::Redo => "Redo",
            Self::ExportWav => "Export as a WAV — asks which stretch, and about the tail",
            Self::ExportMidi => "Export the song as a MIDI file",
            Self::Help => "The guide, which opens this page too",
            Self::ShowRoll => "Show the piano roll",
            Self::ShowMixer => "Show the mixer",
            Self::RackTab => "Rack: Instruments or Prefabs",
            Self::SwapSplit => "Swap which is taller, the arrangement or the editor",
            Self::ToggleTimeline => "Show or hide the arrangement",
            Self::ToolsPanel => "The Tools panel",
            Self::Search => "Search the browser",
            Self::ZoomIn => "Zoom in, about the pointer",
            Self::ZoomOut => "Zoom out, about the pointer",
            Self::DrawTool => "Draw",
            Self::PaintTool => "Paint: notes along a row, or clips along a lane",
            Self::SelectTool => "Select",
            Self::DeleteTool => "Delete (piano roll)",
            Self::SliceTool => "Slice",
            Self::Stretch => "Stretch on or off (arrangement)",
            Self::RollSnap => "Next snap grid (piano roll or arrangement)",
            Self::LaneProperty => "Next property lane: velocity, pan, pitch\u{2026}",
            Self::Ghosts => "Ghost notes from other clips",
            Self::SmartChords => "Chords offered on a placed note",
            Self::ScaleLock => "Keep notes in the key",
            Self::FollowPlayhead => "Roll follows the playhead",
            Self::SelectAll => "Select every note",
            Self::Copy => "Copy",
            Self::Cut => "Cut",
            Self::Paste => "Paste",
            Self::Duplicate => "Duplicate the selection after itself",
            Self::SplitAtMarker => "Cut the selected clips at the marker",
            Self::DeleteSelection => "Delete the selection",
            Self::MuteClips => "Mute the selected clips",
            Self::MuteTrack => "Mute the selected track (mixer showing)",
            Self::SoloTrack => "Solo the selected track (mixer showing)",
            Self::RemoveBand => "Remove the selected EQ band",
            Self::PathPoint => "While drawing a note: a point here — then hold or slide on",
            Self::PathPointBack => "While drawing a note: take the last point back",
            Self::EditLyric => "Type the lyric of the selected notes (vocal track)",
            Self::PitchPen => {
                "Pitch pen on a vocal roll: draw the pitch over the notes (Shift a line, right button back to the notes)"
            }
            Self::SmoothPitch => {
                "Smooth the drawn pitch (selected notes, else the time selection, else all)"
            }
            Self::SnapPitch => "Snap the drawn pitch's held notes to the song's scale",
            Self::ResetPitch => {
                "Pitch back to the notes (selected notes, else the time selection, else all)"
            }
            Self::NoteMenu => "The note menu at the selected note: vibrato, glide, phonemes, pitch",
            Self::AnalyzeClip => {
                "Analyze Musically: the selected audio clip's notes, key and chords"
            }
            Self::AnalyzeCopyNotes => {
                "Analyze Musically: copy the selected notes (or all) for a piano roll"
            }
            Self::AnalyzeCopyScale => "Analyze Musically: copy the scale",
            Self::AnalyzeSelectAll => "Analyze Musically: select every note",
            Self::AnalyzeSpectrogram => "Analyze Musically: waveform or pitch picture",
            Self::AnalyzeChordLane => "Analyze Musically: show or hide the chord lane",
            Self::PasteAtOrigin => {
                "Paste notes where they were heard (under the audio they came from)"
            }
            Self::AnalyzePlaySelection => {
                "Analyze Musically: play the selected notes (or the region)"
            }
            Self::AnalyzeAb => "Analyze Musically: hear the original or your edits (A/B)",
            Self::AnalyzeRender => "Analyze Musically: render the edits into the clip",
            Self::AnalyzeSnap => "Analyze Musically: snap the selected notes to the nearest note",
            Self::AnalyzeFlatten => "Analyze Musically: flatten the selected notes' drift",
            Self::AnalyzeVibrato => "Analyze Musically: vibrato as sung, half, none",
            Self::AnalyzeSelectTool => "Analyze Musically: the Select tool",
            Self::AnalyzeMoveTool => "Analyze Musically: the Move tool",
            Self::AnalyzeZoomSelection => "Analyze Musically: zoom to the selection",
            Self::AnalyzeZoomAll => "Analyze Musically: show all of it",
            Self::AnalyzeNoiseTool => "Analyze Musically: the Noise tool (Clean)",
            Self::AnalyzeMarkerTool => "Analyze Musically: the Marker tool (Slice)",
            Self::Voicebanks => "Voicebanks & Find singers: install and find free singers",
            Self::Quantize => "Quantize the selected notes (all, with none selected) to the grid",
            Self::Glue => "Glue touching notes on the same key into one",
            Self::QuickChop => "Chop the notes into pieces the length of the snap",
            Self::QuantizeStarts => "Quantize only the starts, to the snap, at full strength",
            Self::RepeatTool => "Run the last roll tool again, at its settings",
            Self::OpenArpeggiate => "Open the Arpeggiate tool",
            Self::OpenChop => "Open the Chop tool",
            Self::OpenLengths => "Open the Lengths tool (legato, staccato, fixed…)",
            Self::OpenFlip => "Open the Flip tool",
            Self::OpenFlam => "Open the Flam tool",
            Self::OpenThinOut => "Open the Thin out tool",
            Self::OpenLevels => "Open the Levels tool",
            Self::Fullscreen => "Full screen on or off",
        }
    }

    /// Where this action listens.
    pub fn context(self) -> Context {
        match self {
            Self::Play
            | Self::Stop
            | Self::Metronome
            | Self::Record
            | Self::Save
            | Self::Undo
            | Self::Redo
            | Self::ExportWav
            | Self::ExportMidi
            | Self::Help
            | Self::Voicebanks
            | Self::Fullscreen => Context::Global,
            Self::RemoveBand
            | Self::AnalyzeCopyNotes
            | Self::AnalyzeCopyScale
            | Self::AnalyzeSelectAll
            | Self::AnalyzeSpectrogram
            | Self::AnalyzeChordLane
            | Self::AnalyzePlaySelection
            | Self::AnalyzeAb
            | Self::AnalyzeRender
            | Self::AnalyzeSnap
            | Self::AnalyzeFlatten
            | Self::AnalyzeVibrato
            | Self::AnalyzeSelectTool
            | Self::AnalyzeMoveTool
            | Self::AnalyzeZoomSelection
            | Self::AnalyzeZoomAll
            | Self::AnalyzeNoiseTool
            | Self::AnalyzeMarkerTool => Context::Editor,
            Self::PathPoint | Self::PathPointBack => Context::Drawing,
            _ => Context::Studio,
        }
    }

    /// FL's bindings, as the window has always had them.
    fn defaults(self) -> &'static [&'static str] {
        match self {
            Self::Play => &["Space"],
            Self::Stop => &["Home"],
            Self::Metronome => &["Ctrl+M"],
            Self::Record => &["R"],
            Self::LegatoOrPlayMode => &["Ctrl+L"],
            Self::Save => &["Ctrl+S"],
            Self::Undo => &["Ctrl+Z"],
            Self::Redo => &["Ctrl+Shift+Z", "Ctrl+Y"],
            Self::ExportWav => &["Ctrl+E"],
            Self::ExportMidi => &["Ctrl+Shift+E"],
            Self::Help => &["F1"],
            Self::ShowRoll => &["1"],
            Self::ShowMixer => &["2"],
            Self::RackTab => &["F"],
            Self::SwapSplit => &["Tab"],
            Self::ToggleTimeline => &["Ctrl+T"],
            Self::ToolsPanel => &["T"],
            Self::Search => &["Ctrl+F"],
            Self::ZoomIn => &["+", "="],
            Self::ZoomOut => &["-", "_"],
            Self::DrawTool => &["P"],
            Self::PaintTool => &["B"],
            Self::SelectTool => &["E"],
            Self::DeleteTool => &["D"],
            Self::SliceTool => &["C"],
            Self::Stretch => &["S"],
            Self::RollSnap => &["G"],
            Self::LaneProperty => &["L"],
            Self::Ghosts => &["O"],
            Self::SmartChords => &["H"],
            Self::ScaleLock => &["K"],
            Self::FollowPlayhead => &["Shift+F"],
            Self::SelectAll => &["Ctrl+A"],
            Self::Copy => &["Ctrl+C"],
            Self::Cut => &["Ctrl+X"],
            Self::Paste => &["Ctrl+V"],
            // Ctrl+B was a second Duplicate until the cut asked for it;
            // Duplicate keeps Ctrl+D.
            Self::Duplicate => &["Ctrl+D"],
            Self::SplitAtMarker => &["Ctrl+B"],
            Self::DeleteSelection => &["Delete", "Backspace"],
            Self::MuteClips => &["Ctrl+Shift+M"],
            Self::MuteTrack => &["M"],
            Self::SoloTrack => &["N"],
            Self::RemoveBand => &["Delete", "Backspace"],
            Self::PathPoint => &["S"],
            Self::PathPointBack => &["Backspace"],
            Self::EditLyric => &["Enter"],
            Self::PitchPen => &["Shift+P"],
            Self::SmoothPitch => &["Alt+S"],
            Self::SnapPitch => &["Alt+Q"],
            Self::ResetPitch => &["Alt+R"],
            Self::NoteMenu => &["Alt+Enter"],
            Self::AnalyzeClip => &["Ctrl+Shift+A"],
            Self::AnalyzeCopyNotes => &["Ctrl+C"],
            Self::AnalyzeCopyScale => &["Ctrl+Shift+C"],
            Self::AnalyzeSelectAll => &["Ctrl+A"],
            Self::AnalyzeSpectrogram => &["Tab"],
            Self::AnalyzeChordLane => &["C"],
            Self::PasteAtOrigin => &["Ctrl+Shift+V"],
            Self::AnalyzePlaySelection => &["Enter"],
            Self::AnalyzeAb => &["B"],
            Self::AnalyzeRender => &["Ctrl+Enter"],
            Self::AnalyzeSnap => &["Q"],
            Self::AnalyzeFlatten => &["F"],
            Self::AnalyzeVibrato => &["V"],
            Self::AnalyzeSelectTool => &["S"],
            Self::AnalyzeMoveTool => &["M"],
            Self::AnalyzeZoomSelection => &["Z"],
            Self::AnalyzeZoomAll => &["Shift+Z"],
            Self::AnalyzeNoiseTool => &["N"],
            Self::AnalyzeMarkerTool => &["K"],
            Self::Voicebanks => &["Ctrl+Shift+Y"],
            Self::Quantize => &["Ctrl+Q"],
            Self::Glue => &["Ctrl+G"],
            Self::QuickChop => &["Ctrl+U"],
            Self::QuantizeStarts => &["Shift+Q"],
            Self::RepeatTool => &["Ctrl+Shift+T"],
            Self::OpenArpeggiate => &["Alt+A"],
            Self::OpenChop => &["Alt+U"],
            Self::OpenLengths => &["Alt+L"],
            Self::OpenFlip => &["Alt+Y"],
            Self::OpenFlam => &["Alt+F"],
            Self::OpenThinOut => &["Alt+W"],
            Self::OpenLevels => &["Alt+X"],
            Self::Fullscreen => &["F11"],
        }
    }

    fn default_chords(self) -> Vec<Chord> {
        self.defaults()
            .iter()
            .filter_map(|text| Chord::parse(text))
            .collect()
    }
}

/// What each action is bound to. One entry per action, in [`Action::ALL`]'s
/// order; an action may have several chords (Redo has two by default) or
/// none, once a rebind has taken its only one away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    bound: Vec<(Action, Vec<Chord>)>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self {
            bound: Action::ALL
                .into_iter()
                .map(|action| (action, action.default_chords()))
                .collect(),
        }
    }
}

/// Between two chords of one action, on the page and in the file.
const CHORD_SEPARATOR: &str = " / ";

impl Keymap {
    /// What the page says for an action nothing is bound to.
    pub const UNBOUND: &'static str = "\u{2014}";

    /// The chords bound to `action`.
    pub fn chords(&self, action: Action) -> &[Chord] {
        self.bound
            .iter()
            .find(|(a, _)| *a == action)
            .map_or(&[], |(_, chords)| chords.as_slice())
    }

    /// The chords as the page writes them: `Ctrl+Shift+Z / Ctrl+Y`, or
    /// [`Keymap::UNBOUND`].
    pub fn label(&self, action: Action) -> String {
        let chords = self.chords(action);
        if chords.is_empty() {
            return Self::UNBOUND.to_string();
        }
        chords
            .iter()
            .map(Chord::label)
            .collect::<Vec<_>>()
            .join(CHORD_SEPARATOR)
    }

    /// What `chord` means where `context` is listening: an action in that
    /// context or a global one.
    pub fn action(&self, chord: &Chord, context: Context) -> Option<Action> {
        self.bound
            .iter()
            .find(|(action, chords)| {
                chords.contains(chord)
                    && (action.context() == Context::Global || action.context() == context)
            })
            .map(|(action, _)| *action)
    }

    /// What a key press means, given both the chord it is and the symbol it
    /// **typed**.
    ///
    /// The chord first. Then, only when shift was held on a key that is not
    /// a letter and the chord itself is bound to nothing, the typed symbol
    /// on its own: `+` is Shift+= on a US keyboard and its own key on
    /// another, and the window has always taken both for zoom. A letter has
    /// no such fallback — Shift+M is not M — and a binding to the shifted
    /// chord itself always wins over what it happens to type.
    pub fn action_of_press(
        &self,
        chord: &Chord,
        typed: Option<ChordKey>,
        context: Context,
    ) -> Option<Action> {
        if let Some(action) = self.action(chord, context) {
            return Some(action);
        }
        let fallback = match (chord.shift, chord.key, typed) {
            (true, ChordKey::Char(pressed), Some(ChordKey::Char(typed)))
                if !pressed.is_alphabetic() && typed != pressed =>
            {
                Chord::new(chord.ctrl, false, chord.alt, ChordKey::Char(typed))
            }
            _ => return None,
        };
        self.action(&fallback, context)
    }

    /// Binds `action` to `chord` and nothing else, and takes the chord away
    /// from any action that could have heard it too. Returns those actions,
    /// so the page can say what was taken from whom — a chord that silently
    /// meant two things would be the worst outcome of a rebind.
    pub fn rebind(&mut self, action: Action, chord: Chord) -> Vec<Action> {
        let mut taken = Vec::new();
        for (other, chords) in &mut self.bound {
            if *other == action {
                continue;
            }
            if other.context().overlaps(action.context()) && chords.contains(&chord) {
                chords.retain(|c| *c != chord);
                taken.push(*other);
            }
        }
        if let Some((_, chords)) = self.bound.iter_mut().find(|(a, _)| *a == action) {
            *chords = vec![chord];
        }
        taken
    }

    /// Every default back.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Whether anything differs from the defaults.
    pub fn is_changed(&self) -> bool {
        *self != Self::default()
    }

    /// What differs from the defaults, as `(action id, chords)` pairs — the
    /// form the settings file keeps. An unbound action is an empty string.
    /// Only the differences, so the file holds a person's few changes rather
    /// than a copy of every default that would go stale the day one moved.
    pub fn overrides(&self) -> Vec<(String, String)> {
        self.bound
            .iter()
            .filter(|(action, chords)| *chords != action.default_chords())
            .map(|(action, chords)| {
                let text = chords
                    .iter()
                    .map(Chord::label)
                    .collect::<Vec<_>>()
                    .join(CHORD_SEPARATOR);
                (action.id().to_string(), text)
            })
            .collect()
    }

    /// The defaults with `overrides` applied. An id this build has no action
    /// for, or a chord it cannot read, leaves the default in place: a
    /// settings file from a newer build or a hand edit must not cost every
    /// other binding.
    pub fn with_overrides(overrides: &[(String, String)]) -> Self {
        let mut map = Self::default();
        for (id, text) in overrides {
            let Some(action) = Action::from_id(id) else {
                continue;
            };
            let chords: Vec<Chord> = if text.trim().is_empty() {
                Vec::new()
            } else {
                let parsed: Option<Vec<Chord>> = text
                    .split(CHORD_SEPARATOR.trim())
                    .map(Chord::parse)
                    .collect();
                match parsed {
                    Some(chords) => chords,
                    None => continue,
                }
            };
            if let Some((_, bound)) = map.bound.iter_mut().find(|(a, _)| *a == action) {
                *bound = chords;
            }
        }
        map
    }
}

/// The page listening for a new shortcut.
///
/// A chord is made of a key and the modifiers held with it, and a person
/// presses those in some order and lets go of them in some other. So the
/// listener remembers the key that went down and the modifiers that were
/// down with it, and commits when **that key comes up** — with the modifiers
/// held at the press *or* at the release, so Ctrl let go a moment early is
/// still Ctrl. Modifier keys are not chord keys (`ChordKey::of` is `None`
/// for them), so pressing and releasing Ctrl alone is not a binding, and a
/// second key pressed before the first comes up is the one listened for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rebind {
    action: Action,
    /// The key that is down and the modifiers that were down when it went.
    pending: Option<(ChordKey, (bool, bool, bool))>,
}

impl Rebind {
    pub fn new(action: Action) -> Self {
        Self {
            action,
            pending: None,
        }
    }

    pub fn action(&self) -> Action {
        self.action
    }

    /// Whether a key is down and the chord is waiting on its release.
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// A key went down. Never commits: a chord is read on the way up.
    pub fn press(
        &mut self,
        key: Option<ChordKey>,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) -> Option<Chord> {
        if let Some(key) = key {
            self.pending = Some((key, (ctrl, shift, alt)));
        }
        None
    }

    /// A key came up. The chord, when it was the key being listened for.
    pub fn release(
        &mut self,
        key: Option<ChordKey>,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) -> Option<Chord> {
        let (held, (c, s, a)) = self.pending?;
        if key != Some(held) {
            return None;
        }
        self.pending = None;
        Some(Chord::new(c || ctrl, s || shift, a || alt, held))
    }
}
