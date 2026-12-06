//! An interface scale in Appearance (board report #55, Ty, 2026-12-03:
//! *"interface scale slider in appearance settings"*).
//!
//! On top of the display's own scale, never instead of it: a laptop at 150 %
//! with the slider at 120 % draws at 180 %. Kept in the settings file, so it
//! is the same next launch, and live — the window lays itself out again at
//! once.

mod common;

use fontelle_app::settings::Settings;
use fontelle_ui::canvas::SettingControl;
use fontelle_ui::document::StudioHost;

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "fontelle-interface-scale-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn row(session: &fontelle_app::Session) -> usize {
    session
        .settings()
        .iter()
        .position(|r| r.name == "Interface scale")
        .expect("an Interface scale row")
}

#[test]
fn the_row_is_a_slider_in_appearance_from_75_to_200_percent() {
    let dir = scratch("row");
    let path = dir.join("settings.json");
    let mut session =
        common::a_session_for(common::a_clip_project(2)).with_settings_path(path.clone());
    let index = row(&session);
    let appearance = session
        .settings()
        .iter()
        .position(|r| r.name == "Appearance")
        .expect("the Appearance heading");
    assert!(index > appearance, "under Appearance");
    assert!(matches!(
        session.setting_controls()[index],
        SettingControl::Slider { .. }
    ));
    assert!(
        (session.interface_scale() - 1.0).abs() < 1e-6,
        "100% to begin with"
    );
    assert_eq!(session.settings()[index].detail, "100%");

    session.set_setting_fraction(index, 1.0);
    assert!((session.interface_scale() - 2.0).abs() < 1e-6);
    session.set_setting_fraction(index, 0.0);
    assert!((session.interface_scale() - 0.75).abs() < 1e-6);
    // Lands on a step of five, so the value reads as a round number.
    session.set_setting_fraction(index, 0.38);
    let scale = session.interface_scale();
    assert!(
        ((scale * 20.0).round() - scale * 20.0).abs() < 1e-4,
        "{scale}"
    );
    assert_eq!(
        session.settings()[index].detail,
        format!("{}%", (scale * 100.0).round())
    );
    let (saved, _) = Settings::load_from(&path);
    assert!(
        (saved.interface_scale() - scale).abs() < 1e-6,
        "kept in the file"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_window_lays_itself_out_again_at_the_new_scale() {
    let dir = scratch("live");
    let session = common::a_session_for(common::a_clip_project(2))
        .with_settings_path(dir.join("settings.json"));
    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1600, 1000),
    );
    w.resize_physical(1600, 1000, 1.0);
    let (width, _) = w.window_points();
    assert!((width - 1600.0).abs() < 1.0, "{width}");

    let index = {
        let doc = w.document();
        doc.settings()
            .iter()
            .position(|r| r.name == "Interface scale")
            .unwrap()
    };
    // 125 %: (1.25 - 0.75) / (2.0 - 0.75) of the way along.
    w.document_mut().set_setting_fraction(index, 0.4);
    w.idle(std::time::Duration::from_millis(20));
    // It glides there; a long frame lands it.
    w.frame(1.0);
    let (width, height) = w.window_points();
    assert!(
        (width - 1280.0).abs() < 1.0 && (height - 800.0).abs() < 1.0,
        "1600x1000 pixels at 125% is 1280x800 points: {width}x{height}"
    );
    // And on top of the display's own scale.
    w.resize_physical(1600, 1000, 2.0);
    let (width, _) = w.window_points();
    assert!((width - 640.0).abs() < 1.0, "200% x 125%: {width}");
    std::fs::remove_dir_all(&dir).ok();
}

/// > *"the scale change slider also was changing the scale of the menu as you
/// > dragged it making it behave in weird ways and the slider visually didn't
/// > update at all it stayed frozen but the window dragged around crazy ...
/// > maybe like wait till after the drag end to update it ... and smooth
/// > between the old and new size for a nice transition."* (Ty, 2026-12-06)
#[test]
fn the_scale_waits_for_the_slider_to_be_let_go_and_then_glides_there() {
    use winit::event::MouseButton;
    let dir = scratch("glide");
    let session = common::a_session_for(common::a_clip_project(2))
        .with_settings_path(dir.join("settings.json"));
    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1600, 1000),
    );
    w.resize_physical(1600, 1000, 1.0);
    w.open_settings("Appearance");
    let index = w
        .document()
        .settings()
        .iter()
        .position(|r| r.name == "Interface scale")
        .unwrap();
    let groove = |w: &fontelle_ui::Windowless| w.setting_control_rect(index);
    let before = groove(&w);

    // Held: the slider moves, the window does not.
    for f in [0.1, 0.2, 0.3, 0.4] {
        w.drag_setting_slider(index, f);
        w.frame(0.016);
        assert!((w.interface_zoom() - 1.0).abs() < 1e-9, "held at {f}");
    }
    let target = f64::from(w.document().interface_scale());
    assert!(target > 1.1, "the slider says where it is going: {target}");
    // And the window draws it there: the read-out follows the drag (it sat
    // at the old value — *"the slider visually didn't update at all"*).
    assert_eq!(
        w.setting_detail(index),
        Some(format!("{}%", (target * 100.0).round())),
        "the slider as drawn"
    );
    assert_eq!(groove(&w), before, "the groove stays under the pointer");

    // Let go: on its way, then there.
    w.release_studio(MouseButton::Left);
    w.frame(0.05);
    let partway = w.interface_zoom();
    assert!(partway > 1.0 && partway < target, "gliding: {partway}");
    w.frame(1.0);
    assert!(
        (w.interface_zoom() - target).abs() < 1e-6,
        "{}",
        w.interface_zoom()
    );
    std::fs::remove_dir_all(&dir).ok();
}
