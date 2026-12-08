//! The studio's window with no window behind it: presses, drags and
//! releases delivered through the same functions a mouse's events reach
//! (`editor_pointer_moved`, `editor_pressed`, `press`, …), so a test can
//! see what a click on a button *does* — not only that the layout puts the
//! button there. No event loop, no surface, no GPU: nothing is drawn.

use super::{EditorKind, MouseButton, WindowApp, WindowOptions};
use crate::canvas::{SingerPanelLayout, VoicebankTab};
use crate::document::StudioHost;
use crate::layout::{Rect, editor_window_layout};
use crate::theme::Theme;

/// See the module doc.
pub struct Windowless {
    app: WindowApp,
}

impl Windowless {
    /// The studio over `document`, its window `size` points across.
    pub fn new(document: Box<dyn StudioHost>, theme: Theme, size: (u32, u32)) -> Self {
        let mut app = WindowApp::new(WindowOptions {
            document: Some(document),
            theme,
            size,
            ..WindowOptions::default()
        });
        app.refresh_studio();
        Self { app }
    }

    /// The same, with `host` as the transport the bar drives.
    pub fn with_host(mut self, host: Box<dyn crate::transport::TransportHost>) -> Self {
        self.app.options.host = Some(host);
        self.app.view = self
            .app
            .options
            .host
            .as_mut()
            .map(|h| h.view())
            .unwrap_or_default();
        self
    }

    /// The arrangement's ruler, where a press moves the time marker.
    pub fn timeline_ruler(&self) -> Rect {
        self.app.timeline_layout.ruler
    }

    /// The selected channel's instrument panel, open as its window would be
    /// at `size` points.
    pub fn open_instrument_panel(&mut self, size: (f32, f32)) {
        let body = editor_window_layout(size.0, size.1, &self.app.options.theme.metrics).body;
        self.app
            .windowless
            .retain(|(kind, _)| *kind != EditorKind::Instrument);
        self.app.windowless.push((EditorKind::Instrument, body));
        self.settle();
    }

    /// The instrument window closed, as its close button closes it.
    pub fn close_instrument_panel(&mut self) {
        self.app
            .windowless
            .retain(|(kind, _)| *kind != EditorKind::Instrument);
        self.app.close_editor(EditorKind::Instrument);
        self.settle();
    }

    /// The SoundFont suite's page as it is laid out now (#64).
    pub fn suite_layout(&self) -> &crate::canvas::SuiteLayout {
        &self.app.suite_layout
    }

    /// Where the instrument window draws the control at `address`, when it
    /// is wholly on it.
    pub fn instrument_cell(&self, address: &str) -> Option<Rect> {
        let view = self.app.instrument.as_ref()?;
        view.groups.iter().enumerate().find_map(|(g, group)| {
            let p = group
                .params
                .iter()
                .position(|param| param.address.as_str() == address)?;
            self.app
                .instrument_layout
                .control(g, p)
                .filter(|r| !r.is_empty())
        })
    }

    /// The wheel turned `dy` notches (up positive) over `(x, y)` in the
    /// instrument window.
    pub fn wheel_instrument_panel(&mut self, x: f32, y: f32, dy: f32) {
        self.app.editor_pointer_moved(EditorKind::Instrument, x, y);
        self.app.editor_wheel(EditorKind::Instrument, x, y, 0.0, dy);
        self.settle();
    }

    /// The singer panel as it is laid out now.
    pub fn singer_layout(&self) -> &SingerPanelLayout {
        &self.app.singer_layout
    }

    /// A left click at `(x, y)` in the instrument panel's window.
    pub fn click_instrument_panel(&mut self, x: f32, y: f32) {
        self.app.editor_pointer_moved(EditorKind::Instrument, x, y);
        self.app
            .editor_pressed(EditorKind::Instrument, MouseButton::Left);
        self.app.editor_released(EditorKind::Instrument);
        self.settle();
    }

    /// A left-button drag in the instrument panel's window, `from` to `to`.
    pub fn drag_instrument_panel(&mut self, from: (f32, f32), to: (f32, f32)) {
        let kind = EditorKind::Instrument;
        self.app.editor_pointer_moved(kind, from.0, from.1);
        self.app.editor_pressed(kind, MouseButton::Left);
        for step in 1..=8 {
            let t = step as f32 / 8.0;
            self.app.editor_pointer_moved(
                kind,
                from.0 + (to.0 - from.0) * t,
                from.1 + (to.1 - from.1) * t,
            );
        }
        self.app.editor_released(kind);
        self.settle();
    }

    /// A left click at `(x, y)` in the studio's own window.
    pub fn click_studio(&mut self, x: f32, y: f32) {
        self.app.cursor = (x, y);
        self.app.press(winit::event::MouseButton::Left, x, y);
        self.app.studio_released();
        self.settle();
    }

    /// A click as the event loop delivers it: the press and the release and
    /// nothing read from the document after — what the loop's next pass
    /// finds. See [`make_pending_editors`](Self::make_pending_editors).
    pub fn click_studio_unsettled(&mut self, x: f32, y: f32) {
        self.app.cursor = (x, y);
        self.app.press(winit::event::MouseButton::Left, x, y);
        self.app.studio_released();
    }

    /// `button` going down at `(x, y)` in the studio's own window, and
    /// staying down.
    pub fn press_studio(&mut self, button: winit::event::MouseButton, x: f32, y: f32) {
        self.app.cursor = (x, y);
        self.app.press(button, x, y);
        self.settle();
    }

    /// `button` coming up in the studio's window, wherever the pointer is.
    pub fn release_studio(&mut self, button: winit::event::MouseButton) {
        self.app.released(button);
        self.settle();
    }

    /// The pointer moving to `(x, y)` in the studio's window.
    pub fn move_studio(&mut self, x: f32, y: f32) {
        self.app.pointer_moved(x, y);
    }

    /// One frame `dt` seconds after the last: what moves on its own moves.
    pub fn frame(&mut self, dt: f32) {
        self.app.frame_motion(dt);
        self.settle();
    }

    /// The arrangement's area, and where its view is scrolled to in time.
    pub fn timeline_frame(&self) -> Rect {
        self.app.layout.timeline.frame
    }

    pub fn timeline_scroll_tick(&self) -> fontelle_types::Tick {
        self.app.timeline.view.scroll_tick
    }

    /// How many clips the arrangement shows.
    pub fn clip_count(&self) -> usize {
        self.app.clips.len()
    }

    /// The window idling for `time`, as its loop does between events: the
    /// document's work done and the view read again, every few
    /// milliseconds.
    pub fn idle(&mut self, time: std::time::Duration) {
        let until = std::time::Instant::now() + time;
        while std::time::Instant::now() < until {
            self.settle();
            // What the live loop does every pass: a job beside the window
            // (a bounce, a measure) is looked in on and, once done, landed.
            self.app.poll_job();
            // And turns the automated knobs to the playhead, as `tick` does.
            self.app.follow_automation(false);
            self.app.follow_interface_scale();
            self.app.tick_hover_hear();
            self.app.settle_audition();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// The window resized to `width`×`height` pixels on a display at
    /// `device` scale, as the compositor says it — the interface scale is
    /// put on top, as it is for a real window.
    pub fn resize_physical(&mut self, width: u32, height: u32, device: f64) {
        self.app.windowless_surface = Some((width, height, device));
        self.app
            .resize(width, height, device * self.app.interface_zoom);
    }

    /// How large the window is in its own points.
    pub fn window_points(&self) -> (f32, f32) {
        (self.app.layout.window.width, self.app.layout.window.height)
    }

    /// Which tab of the voicebanks page is open, if it is.
    pub fn voicebank_page(&self) -> Option<VoicebankTab> {
        self.app.vocal_edit.page.as_ref().map(|p| p.tab)
    }

    /// Closes the voicebanks page and the singer picker.
    pub fn close_pages(&mut self) {
        self.app.vocal_edit.page = None;
        self.app.close_singer_picker();
    }

    /// The singer picker's cards, while it is open.
    pub fn picker_cards(&self) -> Vec<Rect> {
        self.app
            .vocal_edit
            .picker
            .as_ref()
            .and_then(|p| p.layout.as_ref())
            .map(|l| l.cards.iter().map(|c| c.frame).collect())
            .unwrap_or_default()
    }

    /// What the status line says.
    pub fn status(&self) -> &str {
        &self.app.status
    }

    pub fn document(&self) -> &dyn StudioHost {
        self.app
            .options
            .document
            .as_deref()
            .expect("a windowless studio has its document")
    }

    // --- the roll's smart chords ---

    /// Where a roll toolbar chip is.
    pub fn roll_chip(&self, control: crate::canvas::RollControl) -> Option<Rect> {
        self.app
            .roll_bar
            .items
            .iter()
            .find(|(c, _)| *c == control)
            .map(|(_, r)| *r)
    }

    /// The middle of the roll's row for `key` at `tick`, on screen.
    pub fn roll_point(&self, tick: fontelle_types::Tick, key: u8) -> (f32, f32) {
        let grid = self.app.roll_layout.grid;
        let row = crate::canvas::key_row(&self.app.roll.view, grid, key);
        (
            crate::canvas::tick_to_x(&self.app.roll.view, grid, tick) + 3.0,
            row.y + row.height / 2.0,
        )
    }

    /// The chord strip, while it is open.
    pub fn chord_strip(&self) -> Option<crate::canvas::ChordStripLayout> {
        self.app.chord_strip_layout()
    }

    /// The chips' chord names, while the strip is open.
    pub fn chord_names(&self) -> Vec<String> {
        self.app
            .chord_strip
            .as_ref()
            .map(|s| s.suggestions.iter().map(|x| x.chord.label()).collect())
            .unwrap_or_default()
    }

    /// The keys the strip has sounding.
    pub fn chord_sounding(&self) -> &[u8] {
        &self.app.chord_sounding
    }

    /// The wheel turned `dy` notches with the pointer at `(x, y)`.
    pub fn wheel_studio(&mut self, x: f32, y: f32, dy: f32) {
        self.app.cursor = (x, y);
        self.app.scroll_roll(0.0, dy);
        self.app.glide_views(10.0);
    }

    /// The arrangement's ruler and grid, and its view.
    pub fn timeline_ruler_and_view(&self) -> (Rect, Rect, crate::canvas::TimelineView) {
        (
            self.app.timeline_layout.ruler,
            self.app.timeline_layout.grid,
            self.app.timeline.view,
        )
    }

    /// The roll's ruler and grid, and its view.
    /// The key the roll keeps a note at `tick` in the open clip to.
    pub fn roll_scale_at(&self, tick: fontelle_types::Tick) -> Option<crate::canvas::RollScale> {
        self.app.roll.scale_at(tick)
    }

    pub fn roll_ruler_and_view(&self) -> (Rect, Rect, crate::canvas::RollView) {
        (
            self.app.roll_layout.ruler,
            self.app.roll_layout.grid,
            self.app.roll.view,
        )
    }

    /// How many flecks of deleted notes are in the air.
    pub fn flecks(&self) -> usize {
        self.app.particles.flecks().len()
    }

    /// The transport bar's signature box.
    pub fn signature_box(&self) -> Rect {
        self.app.bar.signature
    }

    /// The change chosen on the ruler, by its bar.
    pub fn meter_selected(&self) -> Option<u32> {
        self.app.meter_selected
    }

    /// The key change chosen on the ruler, by its bar.
    pub fn key_selected(&self) -> Option<u32> {
        self.app.key_selected
    }

    /// The key change flags on the arrangement's ruler, by bar.
    pub fn key_flags(&self) -> Vec<(u32, Rect)> {
        crate::canvas::key_flags(
            &self.app.timeline.view,
            self.app.timeline_layout.grid,
            self.app.timeline_layout.ruler,
            &self.app.meter,
            &self.app.key_changes,
        )
    }

    /// Row `lane`'s header on the arrangement.
    pub fn lane_header(&self, lane: usize) -> Rect {
        let top =
            crate::canvas::lane_to_y(&self.app.timeline.view, self.app.timeline_layout.grid, lane);
        Rect::new(
            self.app.timeline_layout.headers.x,
            top,
            self.app.timeline_layout.headers.width,
            self.app.timeline.view.lane_height,
        )
    }

    /// Holds (or lets go of) Shift and Ctrl for the presses that follow.
    pub fn hold(&mut self, shift: bool, ctrl: bool) {
        let mut m = winit::keyboard::ModifiersState::empty();
        m.set(winit::keyboard::ModifiersState::SHIFT, shift);
        m.set(winit::keyboard::ModifiersState::CONTROL, ctrl);
        self.app.modifiers = m;
    }

    /// The rows a shift- or ctrl-click has chosen together.
    pub fn lane_set(&self) -> &[usize] {
        &self.app.lane_set
    }

    /// The key the single-note audition is sounding, if any.
    pub fn auditioning(&self) -> Option<u8> {
        self.app.audition.key()
    }

    /// The open menu's rows, and what each says.
    pub fn menu_rows(&self) -> Vec<(Rect, String)> {
        self.app
            .menu
            .as_ref()
            .map(|(_, m)| {
                m.rows
                    .iter()
                    .copied()
                    .zip(m.entries.iter().map(|e| e.label.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The pointer's move, and the hover it brings.
    pub fn hover_studio(&mut self, x: f32, y: f32) {
        self.app.pointer_moved(x, y);
        self.app.update_hover();
    }

    pub fn document_mut(&mut self) -> &mut dyn StudioHost {
        self.app
            .options
            .document
            .as_deref_mut()
            .expect("a windowless studio has its document")
    }

    /// What a frame does before it is drawn: the document's work, and the
    /// window's view of it read again.
    /// The song's meter, as the window last read it.
    pub fn meter(&self) -> &fontelle_types::Meter {
        &self.app.meter
    }

    /// The signature flags on the arrangement's ruler, by the bar each
    /// starts.
    pub fn meter_flags(&self) -> Vec<(u32, Rect)> {
        crate::canvas::meter_flags(
            &self.app.timeline.view,
            self.app.timeline_layout.grid,
            self.app.timeline_layout.ruler,
            &self.app.meter,
        )
    }

    /// An arrow key: `dx` across, `dy` down, with whatever [`hold`](Self::hold)
    /// says is held.
    pub fn press_key_arrow(&mut self, dx: i32, dy: i32) {
        self.app.arrow(dx, dy);
        self.settle();
    }

    /// A key pressed while the browser has the pointer's attention: what
    /// the studio's keyboard does with it when a list holds the keys.
    pub fn browser_key(&mut self, key: winit::keyboard::Key) {
        self.app.browser_list_key(&key);
        self.settle();
    }

    /// The browser's tab `mode`, chosen as its tab chooses it.
    pub fn show_browser_mode(&mut self, mode: crate::canvas::BrowserMode) {
        self.app.show_browser_mode(mode);
        self.settle();
    }

    /// The size the effect window would open at for insert `slot` on
    /// `strip`, as its window is sized when it opens.
    pub fn effect_window_size(&mut self, strip: usize, slot: usize) -> (u32, u32) {
        self.app.open_insert(strip, slot);
        self.app.editor_open_size(EditorKind::Effect).0
    }

    /// Insert `slot` on `strip`, open in its window at `size` points.
    pub fn open_effect_window(&mut self, strip: usize, slot: usize, size: (f32, f32)) {
        self.app.open_insert(strip, slot);
        let body = editor_window_layout(size.0, size.1, &self.app.options.theme.metrics).body;
        self.app
            .windowless
            .retain(|(kind, _)| *kind != EditorKind::Effect);
        self.app.windowless.push((EditorKind::Effect, body));
        self.settle();
    }

    /// A Master's deck, where its window lays it — `None` on any other
    /// effect.
    pub fn master_deck(&self) -> Option<crate::canvas::MasterDeckLayout> {
        self.app
            .master_meter
            .is_some()
            .then(|| self.app.master_deck.clone())
    }

    /// A left click at `(x, y)` in the effect window.
    pub fn click_effect_window(&mut self, x: f32, y: f32) {
        self.app.editor_pointer_moved(EditorKind::Effect, x, y);
        self.app
            .editor_pressed(EditorKind::Effect, MouseButton::Left);
        self.app.editor_released(EditorKind::Effect);
        self.settle();
    }

    /// What an editor window of `kind` opens at for what it shows now, in
    /// points — the size the real window is made at, and refitted to when
    /// what it shows changes.
    pub fn editor_open_size(&self, kind: EditorKind) -> (u32, u32) {
        self.app.editor_open_size(kind).0
    }

    /// The least an editor window of `kind` may be dragged to, in points.
    pub fn editor_minimum_size(&self, kind: EditorKind) -> (u32, u32) {
        self.app.editor_open_size(kind).1
    }

    /// The controls of the open `kind` window that its body does not wholly
    /// show — cut off at an edge or given no room at all — by name. Empty is
    /// a window that shows everything in it.
    pub fn editor_overflow(&self, kind: EditorKind) -> Vec<String> {
        let Some(body) = self
            .app
            .windowless
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, body)| *body)
        else {
            return vec!["the window is not open".into()];
        };
        let outside = |r: &Rect| {
            r.is_empty()
                || r.x < body.x - 0.5
                || r.y < body.y - 0.5
                || r.right() > body.right() + 0.5
                || r.bottom() > body.bottom() + 0.5
        };
        let cells = |layout: &crate::canvas::InstrumentLayout,
                     view: Option<&crate::canvas::InstrumentView>| {
            layout
                .cells
                .iter()
                .filter(|(_, _, cell)| outside(cell))
                .map(|(g, p, _)| {
                    view.and_then(|v| v.groups.get(*g))
                        .and_then(|group| group.params.get(*p))
                        .map_or_else(|| format!("knob {g}/{p}"), |param| param.label.clone())
                })
                .collect::<Vec<String>>()
        };
        match kind {
            EditorKind::AudioClip => self
                .app
                .audio_layout
                .rows
                .iter()
                .filter(|(_, r)| outside(r))
                .map(|(field, _)| format!("{field:?}"))
                .collect(),
            EditorKind::Effect
                if self.app.tune.is_none()
                    && self.app.notepad.is_none()
                    && self.app.disgusting_beat.is_none()
                    && self.app.eq.is_none() =>
            {
                cells(&self.app.insert_layout, self.app.insert_view.as_ref())
            }
            EditorKind::Instrument
                if self.app.flopsynth.is_none() && self.app.singer_panel.is_none() =>
            {
                cells(&self.app.instrument_layout, self.app.instrument.as_ref())
            }
            // The designed windows — Flopsynth, DisgustingBeat, the corrector,
            // the pad, the EQ's curve — are laid out to their design size,
            // which is what they open at and the least they may be.
            _ => Vec::new(),
        }
    }

    /// The audio clip editor open on `clip` at `size` points.
    pub fn open_audio_editor(&mut self, clip: fontelle_types::ClipId, size: (f32, f32)) {
        self.app.open_audio_editor(clip);
        let body = editor_window_layout(size.0, size.1, &self.app.options.theme.metrics).body;
        self.app
            .windowless
            .retain(|(kind, _)| *kind != EditorKind::AudioClip);
        self.app.windowless.push((EditorKind::AudioClip, body));
        self.settle();
    }

    /// Where the audio clip editor draws `field`'s row.
    pub fn audio_row(&self, field: crate::canvas::AudioField) -> Option<Rect> {
        self.app
            .audio_layout
            .rows
            .iter()
            .find(|(f, r)| *f == field && !r.is_empty())
            .map(|(_, r)| *r)
    }

    /// Where the audio clip editor shows `field`'s knob, 0 to 1.
    pub fn audio_row_value(&self, field: crate::canvas::AudioField) -> Option<f32> {
        let open = self.app.audio_clip.as_ref()?;
        crate::canvas::audio_row_fraction(open.shown(), field)
    }

    /// A left click at `(x, y)` in the audio clip editor.
    pub fn click_audio_window(&mut self, x: f32, y: f32) {
        self.app.editor_pointer_moved(EditorKind::AudioClip, x, y);
        self.app
            .editor_pressed(EditorKind::AudioClip, MouseButton::Left);
        self.app.editor_released(EditorKind::AudioClip);
        self.settle();
    }

    /// A left press at `from` in the audio clip editor, dragged to `to` in
    /// eight steps and let go there.
    pub fn drag_audio_window(&mut self, from: (f32, f32), to: (f32, f32)) {
        let kind = EditorKind::AudioClip;
        self.app.editor_pointer_moved(kind, from.0, from.1);
        self.app.editor_pressed(kind, MouseButton::Left);
        for step in 1..=8 {
            let t = step as f32 / 8.0;
            self.app.editor_pointer_moved(
                kind,
                from.0 + (to.0 - from.0) * t,
                from.1 + (to.1 - from.1) * t,
            );
        }
        self.app.editor_released(kind);
        self.settle();
    }

    /// The wheel turned `dy` notches (up positive) over `(x, y)` in the
    /// audio clip editor.
    pub fn wheel_audio_window(&mut self, x: f32, y: f32, dy: f32) {
        self.app.editor_pointer_moved(EditorKind::AudioClip, x, y);
        self.app.editor_wheel(EditorKind::AudioClip, x, y, 0.0, dy);
        self.settle();
    }

    /// A right click at `(x, y)` in the audio clip editor.
    pub fn right_click_audio_window(&mut self, x: f32, y: f32) {
        self.app.editor_pointer_moved(EditorKind::AudioClip, x, y);
        self.app
            .editor_pressed(EditorKind::AudioClip, MouseButton::Right);
        self.app.editor_released(EditorKind::AudioClip);
        self.settle();
    }

    /// The playhead put at `sample`, as playback carrying it there would.
    pub fn set_playhead(&mut self, sample: fontelle_types::Sample) {
        self.app.view.position_sample = sample;
        self.app.marker = sample;
    }

    /// The editor column's Mixer tab, as its tab shows it.
    pub fn show_mixer(&mut self) {
        self.app.show_tab(crate::layout::EditorTab::Mixer);
        self.settle();
    }

    /// Mixer strip `strip`'s grip, when its strip is on screen.
    pub fn mixer_grip(&self, strip: usize) -> Option<Rect> {
        self.app
            .mixer
            .strips
            .iter()
            .find(|s| s.index == strip)
            .map(|s| s.grip)
    }

    /// The mixer's strips, left to right, by name.
    pub fn mixer_names(&self) -> Vec<String> {
        self.app
            .mixer_strips
            .iter()
            .map(|s| s.name.clone())
            .collect()
    }

    /// Mixer strip `strip`'s fader as the window draws it, in dB.
    pub fn mixer_strip_gain_db(&self, strip: usize) -> Option<f32> {
        self.app.mixer_strips.get(strip).map(|s| s.gain_db)
    }

    /// Where the open effect's knob labelled `label` sits, 0 to 1, as its
    /// window has it.
    pub fn effect_param_value(&self, label: &str) -> Option<f32> {
        self.app
            .insert_view
            .as_ref()?
            .groups
            .iter()
            .flat_map(|g| g.params.iter())
            .find(|p| p.label == label)
            .map(|p| p.value)
    }

    /// A right click at `(x, y)` in the effect window.
    pub fn right_click_effect_window(&mut self, x: f32, y: f32) {
        self.app.editor_pointer_moved(EditorKind::Effect, x, y);
        self.app
            .editor_pressed(EditorKind::Effect, MouseButton::Right);
        self.app.editor_released(EditorKind::Effect);
        self.settle();
    }

    /// Where the effect window draws the knob labelled `label`.
    pub fn effect_knob(&self, label: &str) -> Option<Rect> {
        let view = self.app.insert_view.as_ref()?;
        self.app
            .insert_layout
            .cells
            .iter()
            .find(|(g, p, _)| {
                view.groups
                    .get(*g)
                    .and_then(|group| group.params.get(*p))
                    .is_some_and(|param| param.label == label)
            })
            .map(|(_, _, cell)| *cell)
    }

    /// The pointer moving to `(x, y)` in the effect window.
    pub fn move_effect_window(&mut self, x: f32, y: f32) {
        self.app.editor_pointer_moved(EditorKind::Effect, x, y);
    }

    /// Whether the deck's Measure button is lit under the pointer.
    pub fn measure_lit(&self) -> bool {
        self.app.hover_measure
    }

    /// Whether `text` is shaped at the Master's big-number size.
    pub fn shaped_big(&mut self, text: &str) -> bool {
        self.app.shape_labels();
        self.app
            .labels
            .get_styled(text, crate::canvas::MASTER_BIG_STYLE)
            .is_some()
    }

    /// What a Master's window was last told.
    pub fn master_meter(&self) -> Option<crate::canvas::MasterMeterView> {
        self.app.master_meter
    }

    /// The effect window's first section heading.
    pub fn effect_first_heading(&self) -> Option<Rect> {
        self.app.insert_layout.headings.first().map(|(_, r)| *r)
    }

    /// The effect window's lowest knob.
    pub fn effect_last_cell(&self) -> Option<Rect> {
        self.app
            .insert_layout
            .cells
            .iter()
            .map(|(_, _, r)| *r)
            .max_by(|a, b| a.bottom().total_cmp(&b.bottom()))
    }

    /// [`shaped`](Self::shaped), for the small size captions are drawn at.
    pub fn shaped_small(&mut self, text: &str) -> bool {
        self.app.shape_labels();
        self.app.labels.get_small(text).is_some()
    }

    /// Whether the instrument window shows Flopsynth — the selected
    /// channel is one.
    pub fn flopsynth_showing(&self) -> bool {
        self.app.flopsynth.is_some()
    }

    /// Flopsynth's Presets page, shown as its tab shows it.
    pub fn show_flop_presets(&mut self) {
        self.app
            .show_flop_page(crate::canvas::FlopsynthPage::Presets);
        self.settle();
        self.app.relayout_editors();
    }

    /// The rows Flopsynth's Presets page draws, by bank row.
    pub fn flop_preset_rows(&self) -> Vec<(usize, Rect)> {
        self.app.flopsynth_layout.presets.rows.clone()
    }

    /// The pointer moving to `(x, y)` in the instrument panel's window.
    pub fn move_instrument_panel(&mut self, x: f32, y: f32) {
        self.app.editor_pointer_moved(EditorKind::Instrument, x, y);
    }

    /// Where the browser's lower list draws row `index`, if it is on screen.
    pub fn browser_preset_row(&self, index: usize) -> Option<Rect> {
        self.app
            .browser
            .preset_rows
            .iter()
            .find(|(row, _)| *row == index)
            .map(|(_, rect)| *rect)
    }

    /// The browser's search box.
    pub fn browser_search(&self) -> Rect {
        self.app.browser.search
    }

    /// The Projects tab's sort button; empty on the other tabs.
    pub fn browser_sort_button(&self) -> Rect {
        self.app.browser.sort
    }

    /// Where the browser's upper list draws row `index`, if it is on screen.
    pub fn browser_file_row(&self, index: usize) -> Option<Rect> {
        self.app
            .browser
            .file_rows
            .iter()
            .find(|(row, _)| *row == index)
            .map(|(_, rect)| *rect)
    }

    /// Whether a typed prompt is open.
    pub fn prompt_open(&self) -> bool {
        matches!(&self.app.menu, Some((super::MenuTarget::NameProject(_), _)))
    }

    /// Types `text` into the open prompt and presses Enter.
    pub fn answer_prompt(&mut self, text: &str) {
        let Some((target, _)) = self.app.menu.clone() else {
            panic!("no prompt is open");
        };
        self.app.menu_filter.set(text.to_string());
        self.app.choose_menu(&target, 0);
        self.settle();
    }

    /// The start menu put up, as a launch puts it up.
    pub fn open_welcome(&mut self) {
        self.app.open_welcome();
        self.settle();
    }

    /// One pass of the loop's reading of the host — what `about_to_wait`
    /// does each time round, the update's restart among it.
    pub fn tick(&mut self) {
        self.app.tick();
        self.settle();
    }

    /// Takes the start menu down, as every way out of it does.
    pub fn leave_welcome(&mut self) {
        self.app.close_welcome();
        self.settle();
    }

    /// Starts the tour over the open song, as the guide's button does.
    pub fn begin_tour(&mut self) {
        self.app.begin_tour();
        self.settle();
    }

    /// Goes to tour step `step`, as Next, Back and the steps menu do.
    pub fn tour_step_to(&mut self, step: usize) {
        self.app.tour_to(step);
        self.settle();
    }

    /// Whether the window has decided to close (a quit, or a restart).
    pub fn quitting(&self) -> bool {
        self.app.quit
    }

    /// Whether the prompt about unsaved changes is up.
    pub fn save_prompt_open(&self) -> bool {
        self.app.save_prompt.is_some()
    }

    /// The start menu's card, while it is up.
    pub fn welcome_layout(&self) -> Option<crate::canvas::WelcomeLayout> {
        self.app.welcome.as_ref().map(|w| w.layout.clone())
    }

    /// The guide, as `?` opens it.
    pub fn open_help(&mut self) {
        self.app.open_help();
        self.settle();
    }

    /// The guide's card as it is laid out now.
    pub fn help_layout(&self) -> crate::canvas::HelpLayout {
        self.app.help_layout()
    }

    /// The settings page, on the section headed `title`.
    pub fn open_settings(&mut self, title: &str) {
        self.app.open_settings_page_at(title);
    }

    pub fn settings_page_open(&self) -> bool {
        self.app.settings_page.is_some()
    }

    /// The settings page as the gear opens it: where it was left.
    pub fn open_settings_page(&mut self) {
        self.app.open_settings_page_where_left();
        self.settle();
    }

    /// The page's × .
    pub fn close_settings_page(&mut self) {
        self.app.close_settings_page();
        self.settle();
    }

    /// The settings page's sections, by heading.
    pub fn settings_sections(&self) -> Vec<String> {
        crate::canvas::settings_sections(&self.app.settings_controls)
            .iter()
            .map(|s| {
                self.app
                    .settings
                    .get(s.heading)
                    .map(|e| e.name.clone())
                    .unwrap_or_default()
            })
            .collect()
    }

    /// A press on section `section` in the page's list.
    pub fn choose_settings_section(&mut self, section: usize) {
        self.app.choose_settings_section(section);
        self.settle();
    }

    /// How far the page's section can scroll.
    pub fn settings_page_scroll_max(&self) -> f32 {
        crate::canvas::settings_page_scroll_max(&self.app.settings_page_layout())
    }

    /// The rows the settings page marks as new, while it is up.
    pub fn settings_marked_rows(&self) -> Vec<usize> {
        self.app
            .settings_page
            .as_ref()
            .map(|page| page.marked.clone())
            .unwrap_or_default()
    }

    /// The confirm modal's question, while one is up.
    pub fn confirm_question(&self) -> Option<String> {
        self.app.confirm.as_ref().map(|c| c.question.clone())
    }

    /// Answers the confirm modal: its confirm button, or its other one.
    pub fn answer_confirm(&mut self, yes: bool) {
        let l =
            crate::canvas::confirm_layout(self.app.layout.window, &self.app.options.theme.metrics);
        let at = if yes { l.confirm } else { l.cancel };
        let (x, y) = (at.x + at.width / 2.0, at.y + at.height / 2.0);
        self.app.cursor = (x, y);
        self.app.press(winit::event::MouseButton::Left, x, y);
        self.app.studio_released();
        self.settle();
    }

    /// The window gaining or losing the keyboard focus, as the compositor
    /// says it.
    pub fn window_focused(&mut self, focused: bool) {
        self.app.focus_changed(focused);
        self.settle();
    }

    /// The transport playing or stopped, as the engine reports it.
    pub fn set_playing(&mut self, playing: bool) {
        self.app.view.playing = playing;
    }

    /// Whether the roll follows the playhead.
    pub fn roll_follows_playhead(&self) -> bool {
        self.document().follows_playhead()
    }

    /// Where clip `id`'s block is in the arrangement, on screen, if it is.
    pub fn clip_rect(&self, id: fontelle_types::ClipId) -> Option<Rect> {
        let grid = self.app.timeline_layout.grid;
        let info = self.app.clips.iter().find(|c| c.id == id)?;
        let block =
            crate::canvas::clip_rect(&self.app.timeline.view, grid, info).intersection(&grid);
        (!block.is_empty()).then_some(block)
    }

    /// The section the page shows and how far it is scrolled, while it is up.
    pub fn settings_page_place(&self) -> Option<(usize, f32)> {
        self.app
            .settings_page
            .as_ref()
            .map(|page| (page.section, page.scroll))
    }

    /// The wheel turned `dy` notches (up positive), wherever the pointer is.
    pub fn wheel_lines(&mut self, dy: f32) {
        self.app.wheel(super::WheelInput::Lines { x: 0.0, y: dy });
    }

    /// Fingers on a touchpad moved `dy` points (up positive), now on the
    /// test's clock.
    pub fn touchpad(&mut self, dy: f32) {
        self.app.test_clock.get_or_insert(0.0);
        self.app.wheel(super::WheelInput::Pixels {
            x: 0.0,
            y: dy,
            lifted: false,
        });
    }

    /// The fingers left the touchpad.
    pub fn touchpad_lift(&mut self) {
        self.app.test_clock.get_or_insert(0.0);
        self.app.wheel(super::WheelInput::Pixels {
            x: 0.0,
            y: 0.0,
            lifted: true,
        });
    }

    /// The rack's list area.
    pub fn rack_list(&self) -> Rect {
        self.app.rack.list
    }

    /// Browser preset row `index`, carried out of the panel and let go at
    /// `(x, y)` in the instrument window — the landing a release there makes.
    pub fn drop_preset_in_instrument_window(&mut self, index: usize, x: f32, y: f32) {
        let was = self.app.pointer_window.replace(EditorKind::Instrument);
        self.app
            .drop_browser_row(super::BrowserRow::Preset(index), x, y);
        self.app.pointer_window = was;
        self.settle();
    }

    /// Channel `index`'s edit button — select it and open its instrument.
    pub fn rack_edit_button(&self, index: usize) -> Option<Rect> {
        self.app
            .rack
            .rows
            .iter()
            .find(|row| row.index == index)
            .map(|row| row.edit)
    }

    /// The windows a press asked for, made as the loop makes them: each at
    /// the size it would be created at. Taken, so they are not made twice.
    pub fn make_pending_editors(&mut self) -> Vec<(EditorKind, (u32, u32))> {
        self.app.prepare_pending_editors();
        std::mem::take(&mut self.app.pending_editors)
            .into_iter()
            .map(|kind| (kind, self.app.editor_open_size(kind).0))
            .collect()
    }

    /// Where the rack draws channel `index`'s row, if it is on screen.
    pub fn rack_row(&self, index: usize) -> Option<Rect> {
        self.app
            .rack
            .rows
            .iter()
            .find(|row| row.index == index)
            .map(|row| row.frame)
    }

    /// The browser's lower list's area.
    pub fn browser_preset_list(&self) -> Rect {
        self.app.browser.presets
    }

    /// The row the browser's lower list is scrolled to.
    pub fn browser_preset_scroll(&self) -> usize {
        self.app.preset_scroll
    }

    /// The open menu's frame.
    pub fn menu_frame(&self) -> Option<Rect> {
        self.app.menu.as_ref().map(|(_, m)| m.frame)
    }

    /// Where the rack is seen, in rows — gliding after a notch.
    pub fn rack_drawn_scroll(&self) -> f32 {
        self.app.list_springs[0].position() / self.app.options.theme.metrics.row_height
    }

    /// The row the rack is scrolled to.
    pub fn rack_scroll_target(&self) -> usize {
        self.app.list_targets()[0] as usize
    }

    /// The wheel turned `dy` notches with the pointer at `(x, y)`.
    pub fn wheel_at(&mut self, x: f32, y: f32, dy: f32) {
        self.app.cursor = (x, y);
        self.app.wheel(super::WheelInput::Lines { x: 0.0, y: dy });
    }

    /// Fingers on a touchpad moved `(dx, dy)` points with the pointer at
    /// `(x, y)`, now on the test's clock.
    pub fn touchpad_at(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        self.app.cursor = (x, y);
        self.app.test_clock.get_or_insert(0.0);
        self.app.wheel(super::WheelInput::Pixels {
            x: dx,
            y: dy,
            lifted: false,
        });
    }

    /// A page key on the open full page.
    pub fn page_key(&mut self, key: crate::canvas::PageKey) {
        self.app.page_key(key);
    }

    /// The guide, as `?` opens it.
    pub fn open_help_page(&mut self) {
        self.app.open_help();
        self.settle();
        // Its paragraphs measured, as the first frame drawn measures them.
        self.app.shape_labels();
        self.animate(0.0);
    }

    /// A press on the guide's section `section`.
    pub fn choose_help_section(&mut self, section: usize) {
        let layout = self.app.help_layout();
        let (x, y) = {
            let r = layout.nav[section];
            (r.x + r.width / 2.0, r.y + r.height / 2.0)
        };
        self.app.press_help(x, y);
        self.app.shape_labels();
        self.settle();
    }

    pub fn close_help_page(&mut self) {
        self.app.close_help();
        self.settle();
    }

    /// The guide's section and scroll, while it is up.
    pub fn help_place(&self) -> Option<(usize, f32)> {
        self.app.help.as_ref().map(|h| (h.section, h.scroll))
    }

    /// How far into sight the open page is (1.0 whole).
    pub fn page_appear(&self) -> f32 {
        self.app.page_alpha()
    }

    /// `seconds` of what moves on its own, a sixtieth at a time (less, for
    /// less), on the test's clock — no sleeping.
    pub fn animate(&mut self, seconds: f32) {
        let mut left = seconds;
        while left > 1e-6 {
            let dt = left.min(1.0 / 60.0);
            *self.app.test_clock.get_or_insert(0.0) += f64::from(dt);
            self.app.frame_motion(dt);
            left -= dt;
        }
    }

    /// A press on settings row `index`, as a click on its control makes.
    /// The interface scale the window is drawn at now.
    pub fn interface_zoom(&self) -> f64 {
        self.app.interface_zoom
    }

    /// What settings row `index`'s read-out says, as the window has it.
    pub fn setting_detail(&self, index: usize) -> Option<String> {
        self.app.settings.get(index).map(|row| row.detail.clone())
    }

    /// Where settings row `index`'s control is drawn.
    pub fn setting_control_rect(&self, index: usize) -> Rect {
        self.app.setting_control_area(index)
    }

    /// Settings slider `index` held and moved to `fraction` of its groove —
    /// the press, the first time, and a drag after.
    pub fn drag_setting_slider(&mut self, index: usize, fraction: f32) {
        let area = self.app.setting_control_area(index);
        let x = area.x + area.width * fraction.clamp(0.0, 1.0);
        self.app.drag = super::Drag::SettingSlider(index);
        self.app.drag_setting(index, x);
        self.settle();
    }

    pub fn press_setting(&mut self, index: usize) {
        self.app.press_setting_row(index, false);
        self.settle();
    }

    /// The theme editor's card, while it is open.
    pub fn theme_editor(&self) -> Option<crate::canvas::ThemeEditorLayout> {
        self.app.theme_editor.as_ref().map(|ed| ed.layout.clone())
    }

    /// The card's colour rows with the palette colour each is.
    pub fn theme_editor_rows(&self) -> Vec<(Rect, String)> {
        self.app.theme_editor.as_ref().map_or_else(Vec::new, |ed| {
            ed.layout
                .rows
                .iter()
                .copied()
                .zip(ed.names.iter().cloned())
                .filter(|(r, _)| r.intersection(&ed.layout.list) == *r)
                .collect()
        })
    }

    /// The look the window is wearing now.
    pub fn window_theme(&self) -> &Theme {
        &self.app.options.theme
    }

    /// The shader code card, while it is open.
    pub fn shader_editor(&self) -> Option<crate::canvas::ShaderEditorLayout> {
        self.app
            .theme_editor
            .as_ref()
            .and_then(|ed| ed.code.as_ref())
            .map(|code| code.layout)
    }

    /// What the code card says is wrong, or `None` while it compiles.
    pub fn shader_problem(&self) -> Option<String> {
        let code = self.app.theme_editor.as_ref()?.code.as_ref()?;
        code.problem.as_ref()?;
        Some(code.problem_words())
    }

    /// `text` typed, a key a character, `\n` as Enter and `\u{8}` as
    /// Backspace — to whatever has the
    /// theme editor's keyboard.
    pub fn type_text(&mut self, text: &str) {
        use winit::keyboard::{Key, NamedKey};
        for c in text.chars() {
            let key = if c == '\n' {
                Key::Named(NamedKey::Enter)
            } else if c == '\u{8}' {
                Key::Named(NamedKey::Backspace)
            } else {
                Key::Character(c.to_string().into())
            };
            self.app.theme_editor_key(&key);
        }
        self.settle();
    }

    /// One turn of the shared song, and the window's view of it read again —
    /// what each pass of the window's loop does while a song is shared.
    pub fn pump_session(&mut self) {
        if let Some(doc) = &mut self.app.options.document {
            doc.pump_session();
        }
        self.app.read_session_now();
    }

    /// The Share panel, opened as its button opens it.
    pub fn open_share_panel(&mut self) {
        self.app.share_open = true;
        self.app.read_session_now();
    }

    /// Where the Share panel's parts are, as the window lays it out now.
    pub fn share_panel(&self) -> crate::canvas::SharePanelLayout {
        self.app.share_panel_layout()
    }

    /// The question a session has up — a card with its answers — if any.
    pub fn question(&self) -> Option<crate::document::SessionQuestion> {
        self.app.session_question.clone()
    }

    /// Answers the card's `n`th button, as a click on it does.
    pub fn answer_question(&mut self, n: usize) {
        self.app.answer_session_question(n);
    }

    /// `text` typed into the open prompt a key at a time: `\n` is Enter,
    /// `\u{1b}` Escape, `\u{8}` Backspace.
    pub fn type_into_prompt(&mut self, text: &str) {
        use winit::keyboard::{Key, NamedKey};
        for c in text.chars() {
            let key = match c {
                '\n' => Key::Named(NamedKey::Enter),
                '\u{1b}' => Key::Named(NamedKey::Escape),
                '\u{8}' => Key::Named(NamedKey::Backspace),
                c => Key::Character(c.to_string().into()),
            };
            self.app.menu_filter_logical_key(&key);
        }
    }

    /// The mixer's *Add effect* menu for strip `strip`, as its empty slot
    /// opens it.
    pub fn open_effect_menu(&mut self, strip: usize) {
        let (x, y) = self.app.cursor;
        let bounds = self.app.layout.window;
        self.app
            .open_menu(super::MenuTarget::AddEffect(strip), x, y, bounds);
    }

    /// The rack's *New instrument* menu.
    pub fn open_new_instrument_menu(&mut self) {
        let (x, y) = self.app.cursor;
        let bounds = self.app.layout.window;
        self.app
            .open_menu(super::MenuTarget::NewInstrument, x, y, bounds);
    }

    /// An automation point's right-click menu, as a right-click on it opens.
    pub fn open_point_menu(&mut self, clip: fontelle_types::ClipId, id: fontelle_types::PointId) {
        let (x, y) = self.app.cursor;
        let bounds = self.app.layout.window;
        self.app
            .open_menu(super::MenuTarget::Point { clip, id }, x, y, bounds);
        self.settle();
    }

    /// The value *Copy value* holds — shared by every knob and point, 0..=1.
    pub fn knob_clipboard(&self) -> Option<f32> {
        self.app.knob_clipboard
    }

    /// Puts `value` on that clipboard, as copying a knob would.
    pub fn set_knob_clipboard(&mut self, value: Option<f32>) {
        self.app.knob_clipboard = value;
    }

    /// The open menu's entries: what each says and whether it can be chosen.
    pub fn menu_entries(&self) -> Vec<(String, bool)> {
        self.app
            .menu
            .as_ref()
            .map(|(_, m)| {
                m.entries
                    .iter()
                    .map(|e| (e.label.clone(), e.enabled))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Clicks the open menu's row whose label starts with `label`.
    pub fn choose_menu_row(&mut self, label: &str) {
        let row = self
            .menu_rows()
            .into_iter()
            .find(|(_, l)| l.starts_with(label))
            .unwrap_or_else(|| panic!("no {label:?} on the menu: {:?}", self.menu_rows()));
        let (x, y) = (row.0.x + row.0.width / 2.0, row.0.y + row.0.height / 2.0);
        self.click_studio(x, y);
        self.settle();
    }

    /// What the open prompt's field shows, if a prompt is open.
    pub fn prompt_field(&self) -> Option<String> {
        self.app
            .text_field()
            .map(|field| field.entry.text().to_string())
    }

    /// The settings page's rows as drawn: each row's name and the caption
    /// on its button (empty for a row that is not one).
    pub fn setting_labels(&self) -> Vec<(String, String)> {
        let doc = self.document();
        doc.settings()
            .into_iter()
            .zip(doc.setting_controls())
            .map(|(entry, control)| {
                let caption = match control {
                    crate::canvas::SettingControl::Button { caption } => caption,
                    _ => String::new(),
                };
                (entry.name, caption)
            })
            .collect()
    }

    /// `action` done as its key does it: a global one wherever, any other
    /// as the studio's.
    pub fn act(&mut self, action: crate::canvas::Action) {
        if !self.app.global_action(action) {
            self.app.studio_action(action);
        }
        self.settle();
    }

    /// Every note of the open clip selected, as Ctrl+A does.
    pub fn select_all_notes(&mut self) {
        self.app.studio_action(crate::canvas::Action::SelectAll);
    }

    /// One tool's dialog opened, as its row on the Tools menu opens it.
    pub fn open_tool(&mut self, kind: crate::canvas::ToolKind) {
        self.app.open_tool_dialog(kind);
    }

    /// A press on `row` of the open tool's dialog, and the button let go
    /// where it went down: a button pressed, a value stepped on.
    pub fn press_tool_row(&mut self, row: crate::canvas::ToolRow) {
        let rect = self.tool_row_rect(row);
        let (x, y) = match self.app.tools.control(row) {
            crate::canvas::ToolControl::Steps => {
                let (_, value, _) = crate::canvas::step_arrows(rect);
                (value.x + value.width / 2.0, value.y + value.height / 2.0)
            }
            _ => (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0),
        };
        self.app.cursor = (x, y);
        self.app.press_tools_panel(x, y);
        self.app.studio_released();
        self.settle();
    }

    /// Where `row` of the open dialog is.
    pub fn tool_row_rect(&self, row: crate::canvas::ToolRow) -> Rect {
        self.app
            .tools_panel
            .as_ref()
            .and_then(|panel| {
                panel
                    .rows
                    .iter()
                    .find(|(r, _)| *r == row)
                    .map(|(_, rect)| *rect)
            })
            .unwrap_or_else(|| panic!("{row:?} is not on the open dialog"))
    }

    /// One of `row`'s arrows pressed: `-1` back, `1` on.
    pub fn press_tool_step(&mut self, row: crate::canvas::ToolRow, delta: i32) {
        let (back, _, forward) = crate::canvas::step_arrows(self.tool_row_rect(row));
        let at = if delta < 0 { back } else { forward };
        let (x, y) = (at.x + at.width / 2.0, at.y + at.height / 2.0);
        self.app.cursor = (x, y);
        self.app.press_tools_panel(x, y);
        self.app.studio_released();
        self.settle();
    }

    /// A press on `row`'s value dragged `dx` pixels across, and let go.
    pub fn drag_tool_value(&mut self, row: crate::canvas::ToolRow, dx: f32) {
        let (_, value, _) = crate::canvas::step_arrows(self.tool_row_rect(row));
        let (x, y) = (value.x + value.width / 2.0, value.y + value.height / 2.0);
        self.app.cursor = (x, y);
        self.app.press_tools_panel(x, y);
        for i in 1..=8 {
            self.app.cursor = (x + dx * i as f32 / 8.0, y);
            self.app.drag_pointer();
        }
        self.app.studio_released();
        self.settle();
    }

    /// The open dialog taken by its title and moved `(dx, dy)`.
    pub fn drag_tool_title(&mut self, dx: f32, dy: f32) {
        let title = self
            .app
            .tools_panel
            .as_ref()
            .expect("a dialog is open")
            .title;
        let (x, y) = (title.x + title.width / 2.0, title.y + title.height / 2.0);
        self.app.cursor = (x, y);
        self.app.press_tools_panel(x, y);
        for i in 1..=4 {
            self.app.cursor = (x + dx * i as f32 / 4.0, y + dy * i as f32 / 4.0);
            self.app.drag_pointer();
        }
        self.app.studio_released();
        self.settle();
    }

    /// The open tool dialog, as laid out now.
    pub fn tool_dialog(&self) -> Option<crate::canvas::ToolsDialog> {
        self.app.tools_panel.clone()
    }

    /// What the tools are set to.
    pub fn tools(&self) -> &crate::canvas::Tools {
        &self.app.tools
    }

    /// Enter, as the studio's keyboard takes it.
    pub fn press_enter(&mut self) {
        let key = winit::keyboard::Key::Named(winit::keyboard::NamedKey::Enter);
        self.app.tool_key(&key);
        self.settle();
    }

    /// Escape, as the studio's keyboard takes it.
    pub fn press_escape(&mut self) {
        let key = winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape);
        if !self.app.tool_key(&key) {
            self.app.roll.clear_selection();
        }
        self.settle();
    }

    /// The tools menu opened from its chip, and its row starting `label`
    /// pressed.
    pub fn choose_tool_menu(&mut self, label: &str) {
        self.app.studio_action(crate::canvas::Action::ToolsPanel);
        self.settle();
        let row = self
            .menu_rows()
            .into_iter()
            .find(|(_, l)| l.starts_with(label))
            .unwrap_or_else(|| panic!("no {label:?} on the tools menu"));
        let (x, y) = (row.0.x + row.0.width / 2.0, row.0.y + row.0.height / 2.0);
        self.click_studio(x, y);
        self.settle();
    }

    /// The roll's selection.
    pub fn selected_notes(&self) -> Vec<fontelle_types::NoteId> {
        self.app.roll.selection().to_vec()
    }

    /// The roll's selection set to `ids`.
    pub fn select_notes(&mut self, ids: &[fontelle_types::NoteId]) {
        self.app.roll.select(ids.to_vec());
    }

    /// The open tool's notes as it would leave them.
    pub fn tool_previews(&self) -> Vec<fontelle_model::Note> {
        self.app.roll_chords().previews
    }

    /// The notes the open tool dims.
    pub fn tool_dimmed(&self) -> Vec<fontelle_types::NoteId> {
        self.app.roll_chords().dimmed
    }

    /// The tip the pointer would show now.
    pub fn tip_now(&self) -> Option<String> {
        self.app.current_tip()
    }

    /// The open tool's dialog shut, as a press away from it shuts it.
    pub fn close_tool(&mut self) {
        let away = self.app.layout.window;
        self.app
            .press_tools_panel(away.right() - 1.0, away.bottom() - 1.0);
    }

    /// What the roll ghosts for the open tool, as `(start, length, key)`.
    pub fn tool_ghosts(&self) -> Vec<(fontelle_types::Tick, fontelle_types::Tick, u8)> {
        if self.app.tools_panel.is_none() {
            return Vec::new();
        }
        self.app
            .roll_chords()
            .ghosts
            .iter()
            .map(|g| (g.start, g.length, g.key))
            .collect()
    }

    /// Whether the studio window is full screen.
    pub fn fullscreen(&self) -> bool {
        self.app.fullscreen
    }

    /// Which line the start menu's quiet row says, while it is up.
    pub fn welcome_notice(&self) -> Option<crate::canvas::StartLine> {
        self.app.welcome.as_ref()?.notice
    }

    /// Whether the next frame can draw `text` as a label: shaped as a frame
    /// shapes before it draws, then looked up as the drawing looks it up.
    /// A string the drawing wants and nothing shaped is drawn as nothing.
    pub fn shaped(&mut self, text: &str) -> bool {
        self.app.shape_labels();
        self.app.labels.get(text).is_some()
    }

    /// Where the open prompt's field is, while one is open.
    pub fn prompt_field_rect(&self) -> Option<Rect> {
        match self.app.active_field() {
            Some((super::TypingField::Prompt, rect, _)) => Some(rect),
            _ => None,
        }
    }

    /// Row `lane`'s name opened for typing, as its menu's Rename does.
    pub fn start_lane_rename(&mut self, lane: usize) {
        self.app.start_rename(super::MenuTarget::Lane(lane));
    }

    /// Where the name being typed is, while a rename is on.
    pub fn rename_field_rect(&self) -> Option<Rect> {
        match self.app.active_field() {
            Some((super::TypingField::Rename, rect, _)) => Some(rect),
            _ => None,
        }
    }

    /// The rename's text, caret and selection, while a rename is on.
    pub fn rename_entry(&self) -> Option<FieldState> {
        self.app.renaming.as_ref()?;
        let e = &self.app.rename_entry;
        Some((e.text().to_string(), e.caret(), e.selection()))
    }

    fn settle(&mut self) {
        if let Some(doc) = &mut self.app.options.document {
            doc.pump();
        }
        self.app.refresh_studio();
        self.app.relayout_editors();
    }
}

/// A field's text, caret and selection, as a test reads them.
pub type FieldState = (String, usize, Option<(usize, usize)>);
