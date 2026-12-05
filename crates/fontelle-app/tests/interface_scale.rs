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
