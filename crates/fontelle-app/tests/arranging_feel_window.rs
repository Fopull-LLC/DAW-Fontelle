//! The arranging-feel round in the real window (`docs/arranging-feel-round.md`):
//! the click that only brings the window back, the roll that follows the
//! playhead, a press on empty grid that only lets go (a preference), the
//! clip that opens where the playhead is, and the prompt that points at
//! preferences an update added.

mod common;

use fontelle_types::{PPQN, Sample};
use fontelle_ui::document::StudioHost;
use winit::event::MouseButton;

fn a_window(tweak: impl FnOnce(&mut fontelle_app::Session)) -> fontelle_ui::Windowless {
    let dir = std::env::temp_dir().join(format!(
        "fontelle-feel-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut session = common::a_session_for(common::a_clip_project(8))
        .with_settings_path(dir.join("settings.json"));
    tweak(&mut session);
    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1600, 1000),
    );
    w.tick();
    w
}

fn note_count(w: &fontelle_ui::Windowless) -> usize {
    w.document().notes().len()
}

/// The sample `tick` (in song ticks) is heard at, at the rig's 120 BPM.
fn sample_of(tick: i64) -> Sample {
    tick * i64::from(common::SR) / (2 * PPQN)
}

// ------------------------------------------------- focus without editing ---

#[test]
fn the_click_that_brings_the_window_back_does_not_draw() {
    let mut w = a_window(|_| {});
    w.window_focused(false);
    w.window_focused(true);
    let (x, y) = w.roll_point(PPQN * 2, 64);
    w.click_studio(x, y);
    assert_eq!(note_count(&w), 0, "the first click only focused the window");
    // The next one is an ordinary click.
    w.click_studio(x, y);
    assert_eq!(note_count(&w), 1);
}

#[test]
fn a_press_that_arrives_before_the_focus_does_not_draw_either() {
    // Wayland can deliver the button before the keyboard enter.
    let mut w = a_window(|_| {});
    w.window_focused(false);
    let (x, y) = w.roll_point(PPQN * 2, 64);
    w.click_studio(x, y);
    w.window_focused(true);
    assert_eq!(note_count(&w), 0);
    w.click_studio(x, y);
    assert_eq!(note_count(&w), 1);
}

#[test]
fn a_click_long_after_the_window_came_back_draws() {
    // Focus came by the keyboard (alt-tab) and the hand arrives later.
    let mut w = a_window(|_| {});
    w.window_focused(false);
    w.window_focused(true);
    w.idle(std::time::Duration::from_millis(450));
    let (x, y) = w.roll_point(PPQN * 2, 64);
    w.click_studio(x, y);
    assert_eq!(note_count(&w), 1);
}

#[test]
fn the_click_that_brings_the_window_back_still_presses_a_button() {
    let mut w = a_window(|_| {});
    let chip = w
        .roll_chip(fontelle_ui::canvas::RollControl::Follow)
        .expect("the follow chip");
    let was = w.roll_follows_playhead();
    w.window_focused(false);
    w.window_focused(true);
    w.click_studio(chip.x + chip.width / 2.0, chip.y + chip.height / 2.0);
    assert_ne!(
        w.roll_follows_playhead(),
        was,
        "a button works on the first click"
    );
}

// ----------------------------------------------------- follow the playhead ---

#[test]
fn the_follow_chip_turns_following_on_and_off_and_is_remembered() {
    let mut w = a_window(|_| {});
    assert!(!w.roll_follows_playhead(), "off until asked for");
    let chip = w
        .roll_chip(fontelle_ui::canvas::RollControl::Follow)
        .expect("the follow chip");
    w.click_studio(chip.x + chip.width / 2.0, chip.y + chip.height / 2.0);
    assert!(w.roll_follows_playhead());
    assert!(w.document().follows_playhead(), "kept in the settings");
    w.click_studio(chip.x + chip.width / 2.0, chip.y + chip.height / 2.0);
    assert!(!w.roll_follows_playhead());
}

#[test]
fn while_playing_the_roll_pages_to_keep_the_playhead_in_sight() {
    let mut w = a_window(|s| s.settings_mut().follow_playhead = true);
    let (_, grid, view) = w.roll_ruler_and_view();
    let shown = (grid.width / view.pixels_per_tick) as i64;
    // Past the right edge of what is on screen.
    let tick = view.scroll_tick + shown + PPQN;
    w.set_playing(true);
    w.set_playhead(sample_of(tick));
    w.frame(1.0 / 60.0);
    let (_, grid, view) = w.roll_ruler_and_view();
    let left = view.scroll_tick;
    let right = left + (grid.width / view.pixels_per_tick) as i64;
    assert!(
        (left..right).contains(&tick),
        "the playhead {tick} is in {left}..{right}"
    );
}

#[test]
fn stopped_or_switched_off_the_roll_stays_where_it_is() {
    for (playing, follow) in [(false, true), (true, false)] {
        let mut w = a_window(|s| s.settings_mut().follow_playhead = follow);
        let (_, grid, view) = w.roll_ruler_and_view();
        let tick = view.scroll_tick + (grid.width / view.pixels_per_tick) as i64 + PPQN;
        w.set_playing(playing);
        w.set_playhead(sample_of(tick));
        w.frame(1.0 / 60.0);
        assert_eq!(
            w.roll_ruler_and_view().2.scroll_tick,
            view.scroll_tick,
            "playing {playing}, follow {follow}"
        );
    }
}

#[test]
fn following_holds_still_while_a_note_is_being_dragged() {
    let mut w = a_window(|s| s.settings_mut().follow_playhead = true);
    let (x, y) = w.roll_point(PPQN, 64);
    w.click_studio(x, y);
    let (_, grid, view) = w.roll_ruler_and_view();
    let tick = view.scroll_tick + (grid.width / view.pixels_per_tick) as i64 + PPQN;
    w.press_studio(MouseButton::Left, x + 2.0, y);
    w.set_playing(true);
    w.set_playhead(sample_of(tick));
    w.frame(1.0 / 60.0);
    assert_eq!(w.roll_ruler_and_view().2.scroll_tick, view.scroll_tick);
    w.release_studio(MouseButton::Left);
}

#[test]
fn follow_is_a_row_under_editing_in_settings() {
    let w = a_window(|_| {});
    let labels: Vec<String> = w.setting_labels().into_iter().map(|(l, _)| l).collect();
    assert!(
        labels.iter().any(|l| l == "Roll follows the playhead"),
        "{labels:?}"
    );
    assert!(
        labels.iter().any(|l| l == "Click empty space to deselect"),
        "{labels:?}"
    );
}

// --------------------------------------------- deselect without drawing ---

#[test]
fn with_the_preference_on_a_click_on_empty_grid_only_deselects() {
    let mut w = a_window(|s| s.settings_mut().deselect_first = true);
    let (x, y) = w.roll_point(0, 64);
    w.click_studio(x, y);
    assert_eq!(note_count(&w), 1);
    assert_eq!(w.selected_notes().len(), 1, "a drawn note is selected");
    let (x, y) = w.roll_point(PPQN * 4, 67);
    w.click_studio(x, y);
    assert_eq!(note_count(&w), 1, "nothing drawn");
    assert!(w.selected_notes().is_empty(), "the selection let go");
    w.click_studio(x, y);
    assert_eq!(note_count(&w), 2, "and now it draws");
}

#[test]
fn with_the_preference_off_a_click_on_empty_grid_draws() {
    let mut w = a_window(|_| {});
    let (x, y) = w.roll_point(0, 64);
    w.click_studio(x, y);
    let (x, y) = w.roll_point(PPQN * 4, 67);
    w.click_studio(x, y);
    assert_eq!(note_count(&w), 2);
}

// ---------------------------------------------- open the clip at the playhead ---

#[test]
fn a_clip_opened_with_the_playhead_inside_it_shows_the_playhead() {
    let mut w = a_window(|_| {});
    let clip = w.document().clips()[0].id;
    let (_, grid, view) = w.roll_ruler_and_view();
    let shown = (grid.width / view.pixels_per_tick) as i64;
    let tick = shown + PPQN * 4; // well inside an eight-bar clip, off screen
    assert!(tick < PPQN * 32);
    w.set_playhead(sample_of(tick));
    let block = w.clip_rect(clip).expect("the clip is on screen");
    w.click_studio(block.x + 6.0, block.y + block.height / 2.0);
    let (_, grid, view) = w.roll_ruler_and_view();
    let left = view.scroll_tick;
    let right = left + (grid.width / view.pixels_per_tick) as i64;
    assert!((left..right).contains(&tick), "{tick} in {left}..{right}");
}

#[test]
fn a_clip_opened_with_the_playhead_already_in_view_keeps_its_scroll() {
    let mut w = a_window(|_| {});
    let clip = w.document().clips()[0].id;
    let before = w.roll_ruler_and_view().2.scroll_tick;
    w.set_playhead(sample_of(PPQN));
    let block = w.clip_rect(clip).expect("the clip is on screen");
    w.click_studio(block.x + 6.0, block.y + block.height / 2.0);
    assert_eq!(w.roll_ruler_and_view().2.scroll_tick, before);
}

// --------------------------------------- new preferences after an update ---

fn an_updated_window() -> fontelle_ui::Windowless {
    let mut w = a_window(|s| {
        let settings = s.settings_mut();
        settings.last_version = Some("0.36.0".to_string());
        settings.launches = 4;
        s.note_version("0.37.0-beta.1");
    });
    w.open_welcome();
    w.leave_welcome();
    w
}

#[test]
fn the_rows_an_update_added_are_known() {
    let mut session = common::a_session_for(common::a_clip_project(2));
    session.settings_mut().last_version = Some("0.36.0".to_string());
    session.settings_mut().launches = 4;
    session.note_version("0.37.0-beta.1");
    let labels = session.settings();
    let new: Vec<String> = session
        .new_setting_rows()
        .into_iter()
        .map(|i| labels[i].name.clone())
        .collect();
    assert_eq!(
        new,
        vec![
            "Click empty space to deselect".to_string(),
            "Roll follows the playhead".to_string()
        ]
    );
}

#[test]
fn no_new_rows_without_an_update() {
    let mut session = common::a_session_for(common::a_clip_project(2));
    session.settings_mut().last_version = Some("0.37.0-beta.1".to_string());
    session.settings_mut().launches = 4;
    session.note_version("0.37.0-beta.1");
    assert!(session.new_setting_rows().is_empty());
    // And a beta that already had them, updating to the release, is not
    // asked again.
    session.settings_mut().last_version = Some("0.37.0-beta.1".to_string());
    session.note_version("0.37.0");
    assert!(session.new_setting_rows().is_empty());
}

#[test]
fn after_an_update_the_studio_offers_to_set_the_new_preferences_up() {
    let mut w = an_updated_window();
    let question = w
        .confirm_question()
        .expect("a prompt about new preferences");
    assert!(question.contains("2 new preferences"), "{question}");
    w.answer_confirm(true);
    assert!(w.settings_page_open());
    let sections = w.settings_sections();
    let (section, _) = w.settings_page_place().expect("a place");
    assert_eq!(sections[section], "Editing");
    let marked = w.settings_marked_rows();
    let labels = w.setting_labels();
    let names: Vec<&str> = marked.iter().map(|i| labels[*i].0.as_str()).collect();
    assert_eq!(
        names,
        vec!["Click empty space to deselect", "Roll follows the playhead"]
    );
    // Marked until the page closes.
    w.close_settings_page();
    assert!(w.settings_marked_rows().is_empty());
}

#[test]
fn not_now_dismisses_it_for_good() {
    let mut w = an_updated_window();
    assert!(w.confirm_question().is_some());
    w.answer_confirm(false);
    assert!(!w.settings_page_open());
    w.open_welcome();
    w.leave_welcome();
    assert!(w.confirm_question().is_none(), "asked once");
}
