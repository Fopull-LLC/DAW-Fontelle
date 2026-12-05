//! The Projects tab's sort button: beside the search box, a menu of orders
//! with the one in use greyed, and the list follows the choice.
//!
//! > *"make a filter button next to the search bar in the projects tab that
//! > lets you change how its ordered (alphabetically, date created, date
//! > modified, etc.)"* (Ty, 2026-12-05)

mod common;

use fontelle_app::ProjectOrder;
use fontelle_ui::canvas::BrowserMode;

fn a_bundle(dir: &std::path::Path, name: &str) {
    let path = dir.join(format!("{name}.fontelle"));
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("project.json"), "{}").unwrap();
}

fn studio(name: &str) -> (fontelle_ui::Windowless, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("fontelle-sort-{name}-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    a_bundle(&dir, "Alpha");
    std::thread::sleep(std::time::Duration::from_millis(30));
    a_bundle(&dir, "Zulu");
    let mut session = common::a_session_for(fontelle_app::blank_project(4, 120.0, 48_000));
    session.set_projects_dir(Some(dir.clone()));
    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1600, 1000),
    );
    w.show_browser_mode(BrowserMode::Projects);
    (w, dir)
}

fn names(w: &fontelle_ui::Windowless) -> Vec<String> {
    w.document()
        .projects()
        .into_iter()
        .map(|p| p.name)
        .collect()
}

#[test]
fn the_button_sits_beside_the_search_box_on_the_projects_tab_only() {
    let (mut w, dir) = studio("beside");
    let (search, sort) = (w.browser_search(), w.browser_sort_button());
    assert!(!sort.is_empty(), "a sort button");
    assert!(sort.x >= search.right(), "to the right of the field");
    assert!((sort.y - search.y).abs() < 0.5, "on its row");
    assert!(
        sort.width <= search.height * 1.5,
        "a button, not a second field"
    );
    w.show_browser_mode(BrowserMode::Sounds);
    assert!(
        w.browser_sort_button().is_empty(),
        "the other tabs have none"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn its_menu_lists_every_order_and_greys_the_one_in_use() {
    let (mut w, dir) = studio("menu");
    let sort = w.browser_sort_button();
    w.click_studio(sort.x + sort.width / 2.0, sort.y + sort.height / 2.0);
    let entries = w.menu_entries();
    for order in ProjectOrder::ALL {
        let row = entries
            .iter()
            .find(|(label, _)| label == order.label())
            .unwrap_or_else(|| panic!("{} on {entries:?}", order.label()));
        assert_eq!(row.1, order != ProjectOrder::Name, "{}", order.label());
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn choosing_an_order_reorders_the_list() {
    let (mut w, dir) = studio("choose");
    assert_eq!(names(&w), ["Alpha", "Zulu"]);
    let sort = w.browser_sort_button();
    w.click_studio(sort.x + sort.width / 2.0, sort.y + sort.height / 2.0);
    w.choose_menu_row(ProjectOrder::NameReversed.label());
    assert_eq!(names(&w), ["Zulu", "Alpha"]);
    assert_eq!(w.document().project_order(), ProjectOrder::NameReversed);

    // And back.
    w.click_studio(sort.x + sort.width / 2.0, sort.y + sort.height / 2.0);
    w.choose_menu_row(ProjectOrder::Name.label());
    assert_eq!(names(&w), ["Alpha", "Zulu"]);
    std::fs::remove_dir_all(&dir).ok();
}
