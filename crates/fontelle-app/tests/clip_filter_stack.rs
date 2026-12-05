//! An audio clip's filters, as a stack of blocks in its window (board report
//! #63, Ty, 2026-12-05: *"shows the filter section empty at the start, with
//! a + new filter button. clicking it adds a filter with the options in a
//! modular filter block in that section and the + new filter button goes
//! below that now and you could click that to add another filter after that
//! one. you should be able to reorder the filters too."*).
//!
//! Driven through the window the way a person would: the button, the
//! block's header (its grip, its bypass, its remove), the knobs' menus, and
//! one undo per thing done.

mod common;

use fontelle_assets::fixtures::build_wav;
use fontelle_ui::canvas::{Action, AudioField, filter_block_parts};
use fontelle_ui::document::{ClipKind, StudioHost};
use fontelle_ui::layout::{EditorKind, Rect};

fn centre(r: Rect) -> (f32, f32) {
    (r.x + r.width / 2.0, r.y + r.height / 2.0)
}

struct Studio {
    w: fontelle_ui::Windowless,
    clip: fontelle_types::ClipId,
    dir: std::path::PathBuf,
}

impl Drop for Studio {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn studio(name: &str) -> Studio {
    let dir = std::env::temp_dir().join(format!(
        "fontelle-filter-stack-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let samples: Vec<f32> = (0..48_000).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
    let path = dir.join("take.wav");
    std::fs::write(&path, build_wav(48_000, 1, &samples)).unwrap();
    let mut session = common::a_session_for(common::a_clip_project(4));
    session.drop_file(&path).expect("the take imports");
    let clip = session
        .clips()
        .into_iter()
        .find(|c| c.kind == ClipKind::Audio)
        .expect("an audio clip")
        .id;
    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 800),
    );
    w.open_audio_editor(clip, (400.0, 560.0));
    let mut s = Studio { w, clip, dir };
    s.refit();
    s
}

impl Studio {
    /// The window at the size it is refitted to now.
    fn refit(&mut self) {
        let (w, h) = self.w.editor_open_size(EditorKind::AudioClip);
        self.w.open_audio_editor(self.clip, (w as f32, h as f32));
    }

    fn data(&self) -> fontelle_types::AudioClipData {
        self.w.document().audio_clip(self.clip).expect("the clip")
    }

    fn ids(&self) -> Vec<u32> {
        self.data().filters.iter().map(|b| b.id).collect()
    }

    fn row(&self, field: AudioField) -> Rect {
        self.w
            .audio_row(field)
            .unwrap_or_else(|| panic!("{field:?} is not on the window"))
    }

    fn click(&mut self, field: AudioField) {
        let (x, y) = centre(self.row(field));
        self.w.click_audio_window(x, y);
        self.refit();
    }

    fn header(&self, id: u32) -> fontelle_ui::canvas::FilterBlockParts {
        filter_block_parts(
            self.row(AudioField::FilterBlock(id)),
            &fontelle_ui::theme::Theme::dark_default().metrics,
        )
    }

    fn menu(&mut self, field: AudioField, starts: &str) {
        let (x, y) = centre(self.row(field));
        self.w.right_click_audio_window(x, y);
        let row = self
            .w
            .menu_rows()
            .into_iter()
            .find(|(_, label)| label.starts_with(starts))
            .unwrap_or_else(|| panic!("no {starts:?} in {:?}", self.w.menu_rows()))
            .0;
        let (x, y) = centre(row);
        self.w.click_audio_window(x, y);
    }
}

#[test]
fn the_section_starts_empty_and_the_button_adds_a_block_each_after_the_last() {
    let mut s = studio("add");
    assert!(s.data().filters.is_empty());
    let before = s.w.editor_open_size(EditorKind::AudioClip);
    s.click(AudioField::AddFilter);
    assert_eq!(s.ids().len(), 1);
    s.click(AudioField::AddFilter);
    let ids = s.ids();
    assert_eq!(ids.len(), 2);
    // The window grew to take them, and the button is still in it.
    let after = s.w.editor_open_size(EditorKind::AudioClip);
    assert!(after.1 > before.1, "{before:?} -> {after:?}");
    assert!(s.w.audio_row(AudioField::AddFilter).is_some());
    let cut = s.w.editor_overflow(EditorKind::AudioClip);
    assert!(cut.is_empty(), "{cut:?}");
    // Under the last block.
    let last_knob = s.row(AudioField::FilterGain(ids[1]));
    assert!(s.row(AudioField::AddFilter).y >= last_knob.bottom() - 0.5);
}

#[test]
fn each_thing_done_to_the_stack_is_one_undo() {
    let mut s = studio("undo");
    s.click(AudioField::AddFilter);
    s.click(AudioField::AddFilter);
    assert_eq!(s.ids().len(), 2);
    s.w.act(Action::Undo);
    s.refit();
    assert_eq!(s.ids().len(), 1);
    s.w.act(Action::Undo);
    s.refit();
    assert!(s.ids().is_empty());
}

#[test]
fn a_blocks_header_bypasses_it_and_removes_it() {
    let mut s = studio("header");
    s.click(AudioField::AddFilter);
    s.click(AudioField::AddFilter);
    let ids = s.ids();
    let (x, y) = centre(s.header(ids[0]).bypass);
    s.w.click_audio_window(x, y);
    assert!(s.data().filters[0].bypass, "bypassed");
    assert!(!s.data().filters[1].bypass, "only that one");
    let (x, y) = centre(s.header(ids[0]).bypass);
    s.w.click_audio_window(x, y);
    assert!(!s.data().filters[0].bypass, "and back");
    let (x, y) = centre(s.header(ids[0]).remove);
    s.w.click_audio_window(x, y);
    s.refit();
    assert_eq!(s.ids(), vec![ids[1]], "the first is gone, the second stays");
    assert!(s.w.audio_row(AudioField::FilterBlock(ids[0])).is_none());
}

#[test]
fn a_block_is_reordered_by_dragging_its_grip() {
    let mut s = studio("reorder");
    for _ in 0..3 {
        s.click(AudioField::AddFilter);
    }
    let ids = s.ids();
    // The third block's grip, dragged up over the first block's header.
    let from = centre(s.header(ids[2]).grip);
    let to = centre(s.row(AudioField::FilterBlock(ids[0])));
    s.w.drag_audio_window(from, (from.0, to.1 - 2.0));
    assert_eq!(s.ids(), vec![ids[2], ids[0], ids[1]]);
    // And one undo puts it back.
    s.w.act(Action::Undo);
    assert_eq!(s.ids(), ids);
}

#[test]
fn a_blocks_knobs_offer_automate_and_type_value() {
    let mut s = studio("knobs");
    s.click(AudioField::AddFilter);
    let id = s.ids()[0];
    s.menu(AudioField::Cutoff(id), "Automate");
    let lanes: Vec<String> =
        s.w.document()
            .clips()
            .into_iter()
            .filter(|c| c.kind == ClipKind::Automation)
            .map(|c| c.name)
            .collect();
    assert!(
        lanes
            .iter()
            .any(|n| n.contains("Filter 1") && n.contains("Cutoff")),
        "a lane for the block's cutoff: {lanes:?}"
    );

    s.menu(AudioField::Cutoff(id), "Type value");
    assert!(s.w.prompt_field().is_some(), "a field to type into opened");
    s.w.type_into_prompt(&format!("{}500 Hz\n", "\u{8}".repeat(12)));
    let cutoff = s.data().filters[0].filter.cutoff_hz;
    assert!((cutoff - 500.0).abs() < 0.5, "typed 500 Hz, got {cutoff}");
}

/// The clip's own knobs take a typed value too — #58 said every knob, and
/// the clip window's had been missed.
#[test]
fn the_clips_boost_takes_a_typed_value_in_db() {
    let mut s = studio("boost");
    s.menu(AudioField::Gain, "Type value");
    s.w.type_into_prompt(&format!("{}-6 dB\n", "\u{8}".repeat(12)));
    assert!(
        (s.data().gain_db + 6.0).abs() < 0.01,
        "{}",
        s.data().gain_db
    );
}

/// More blocks than fit: the window stops growing and scrolls instead —
/// and a block just added is scrolled to, so it and the button under it are
/// in view without hunting for them.
#[test]
fn a_stack_taller_than_the_screen_scrolls() {
    let mut s = studio("scroll");
    for _ in 0..fontelle_types::MAX_CLIP_FILTERS - 1 {
        s.click(AudioField::AddFilter);
        let last = *s.ids().last().unwrap();
        assert!(
            s.w.audio_row(AudioField::FilterGain(last)).is_some(),
            "the block just added is in view"
        );
    }
    let (_, h) = s.w.editor_open_size(EditorKind::AudioClip);
    assert!(h <= 900, "it stopped growing at {h}");
    // Back to the top: the button is below the fold.
    let last = *s.ids().last().unwrap();
    let (x, y) = centre(s.row(AudioField::FilterGain(last)));
    for _ in 0..40 {
        s.w.wheel_audio_window(x, y, 3.0);
    }
    assert!(
        s.w.audio_row(AudioField::AddFilter).is_none(),
        "below the fold"
    );
    let (x, y) = centre(s.row(AudioField::Gain));
    for _ in 0..40 {
        s.w.wheel_audio_window(x, y, -3.0);
    }
    assert!(
        s.w.audio_row(AudioField::AddFilter).is_some(),
        "scrolled to the button"
    );
}
