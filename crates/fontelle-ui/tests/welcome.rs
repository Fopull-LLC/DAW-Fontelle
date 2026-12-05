//! The start menu (TDD §18's first-run half, and every launch after it).
//!
//! > *"you open it it checks for updates and you have the option to upgrade
//! > if theres an update, or open an existing project from your recent
//! > projects or make a new project. this will be the start menu of the
//! > software which is just the panel that helps you get where you need to
//! > go, has the logo, and should also have a section somewhere marking it
//! > as a open source product of Fopull LLC"*
//!
//! The menu is a scene the window draws over the studio until one of its
//! buttons is pressed. Like every canvas here it is a pure view-model: a
//! layout from a rectangle and a count, a hit from a point, and a request
//! back to the window. Nothing in it opens a file or a socket.

use fontelle_ui::UpdateStatus;
use fontelle_ui::canvas::{
    REPOSITORY_URL, RestartMoment, WEBSITE_URL, WHATS_NEW_LABEL, WelcomeHit, WelcomeLayout,
    update_line, update_line_since, update_restart_due, welcome_enter, welcome_hint, welcome_hit,
    welcome_layout,
};
use fontelle_ui::layout::Rect;
use fontelle_ui::theme::{Metrics, Theme};

fn metrics() -> Metrics {
    Theme::dark_default().metrics
}

fn window() -> Rect {
    Rect::new(0.0, 0.0, 1280.0, 720.0)
}

fn within(inner: Rect, outer: Rect) -> bool {
    inner.x >= outer.x - 0.01
        && inner.y >= outer.y - 0.01
        && inner.x + inner.width <= outer.x + outer.width + 0.01
        && inner.y + inner.height <= outer.y + outer.height + 0.01
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

fn centre(r: Rect) -> (f32, f32) {
    (r.x + r.width / 2.0, r.y + r.height / 2.0)
}

/// Every rectangle a person can press, in the order they are drawn.
fn pressables(layout: &WelcomeLayout) -> Vec<Rect> {
    let mut all = vec![
        layout.new_button,
        layout.open_button,
        layout.website,
        layout.repository,
    ];
    all.push(layout.join_button);
    all.push(layout.whats_new);
    // Only where there is room for it beside the company's line.
    if !layout.support_link.is_empty() {
        all.push(layout.support_link);
    }
    if !layout.report_link.is_empty() {
        all.push(layout.report_link);
    }
    all.extend(layout.update_button);
    all.extend(layout.rows.iter().map(|row| row.frame));
    all
}

#[test]
fn everything_sits_inside_the_window_and_nothing_pressable_overlaps() {
    for (w, h) in [(1280.0, 720.0), (900.0, 560.0), (640.0, 400.0)] {
        let window = Rect::new(0.0, 0.0, w, h);
        let layout = welcome_layout(window, &metrics(), 5, true);
        let all: Vec<Rect> = pressables(&layout)
            .into_iter()
            .chain([
                layout.logo,
                layout.title,
                layout.version,
                layout.update,
                layout.footer,
            ])
            .collect();
        for rect in &all {
            assert!(within(*rect, window), "{rect:?} is outside {w}x{h}");
            assert!(!rect.is_empty(), "{rect:?} is empty at {w}x{h}");
        }
        let pressable = pressables(&layout);
        for (i, a) in pressable.iter().enumerate() {
            for b in &pressable[i + 1..] {
                assert!(!overlaps(*a, *b), "{a:?} overlaps {b:?} at {w}x{h}");
            }
        }
    }
}

#[test]
fn the_card_is_centred_in_the_window() {
    let layout = welcome_layout(window(), &metrics(), 3, false);
    let (cx, _) = centre(layout.frame);
    assert!((cx - 640.0).abs() < 1.0, "{:?}", layout.frame);
}

#[test]
fn one_row_per_recent_project_each_with_its_own_forget_button() {
    let layout = welcome_layout(window(), &metrics(), 4, false);
    assert_eq!(layout.rows.len(), 4);
    assert!(layout.empty_recent.is_none());
    for row in &layout.rows {
        assert!(within(row.forget, row.frame), "the × lives in its row");
        assert!(
            row.forget.x > row.frame.x + row.frame.width / 2.0,
            "at the right-hand end"
        );
    }
    // Rows follow one another downwards, newest at the top.
    for pair in layout.rows.windows(2) {
        assert!(pair[1].frame.y >= pair[0].frame.y + pair[0].frame.height);
    }
}

#[test]
fn with_nothing_recent_the_list_says_so_instead_of_being_blank() {
    let layout = welcome_layout(window(), &metrics(), 0, false);
    assert!(layout.rows.is_empty());
    let empty = layout
        .empty_recent
        .expect("a line saying there is nothing yet");
    assert!(within(empty, layout.frame));
}

#[test]
fn a_long_list_is_cut_to_what_fits_rather_than_run_off_the_card() {
    // A short window: the settings cap the list at eight, but the card does
    // not have to hold eight rows, and a row drawn over the buttons is worse
    // than one not drawn.
    let short = Rect::new(0.0, 0.0, 900.0, 400.0);
    let layout = welcome_layout(short, &metrics(), 8, true);
    for row in &layout.rows {
        assert!(within(row.frame, layout.frame));
        assert!(!overlaps(row.frame, layout.new_button));
        assert!(!overlaps(row.frame, layout.footer));
    }
}

#[test]
fn a_message_has_a_line_of_its_own_just_above_the_buttons() {
    // "That project is not there any more" has to land somewhere on the
    // card, and the card is the only thing on screen.
    let layout = welcome_layout(window(), &metrics(), 3, true);
    assert!(within(layout.message, layout.frame));
    assert!(layout.message.y + layout.message.height <= layout.new_button.y);
    assert!(!overlaps(layout.message, layout.update_button.unwrap()));
}

#[test]
fn the_update_button_is_only_there_when_asked_for() {
    assert!(
        welcome_layout(window(), &metrics(), 0, false)
            .update_button
            .is_none()
    );
    let with = welcome_layout(window(), &metrics(), 0, true);
    let button = with.update_button.expect("asked for");
    // Beside the status line, under the version: the two are read together.
    assert!(button.y >= with.version.y + with.version.height);
}

#[test]
fn every_pressable_thing_answers_to_a_point_inside_it() {
    let layout = welcome_layout(window(), &metrics(), 3, true);
    let at = |r: Rect| {
        let (x, y) = centre(r);
        welcome_hit(&layout, x, y)
    };
    assert_eq!(at(layout.new_button), Some(WelcomeHit::NewProject));
    assert_eq!(at(layout.open_button), Some(WelcomeHit::OpenProject));
    assert_eq!(at(layout.update_button.unwrap()), Some(WelcomeHit::Update));
    assert_eq!(at(layout.website), Some(WelcomeHit::Website));
    assert_eq!(at(layout.repository), Some(WelcomeHit::Repository));
    assert_eq!(at(layout.rows[2].frame), Some(WelcomeHit::Recent(2)));
    assert_eq!(at(layout.rows[1].forget), Some(WelcomeHit::Forget(1)));
    // The name half of a row is the row, not the ×.
    let name = Rect::new(
        layout.rows[1].frame.x + 4.0,
        layout.rows[1].frame.y,
        8.0,
        layout.rows[1].frame.height,
    );
    assert_eq!(at(name), Some(WelcomeHit::Recent(1)));
    // The logo, the title, the footer's own words: nothing.
    assert_eq!(at(layout.logo), None);
    assert_eq!(at(layout.title), None);
    assert_eq!(welcome_hit(&layout, -1.0, -1.0), None);
}

#[test]
fn the_status_line_says_what_the_check_found_and_when_there_is_something_to_press() {
    let line = |status: &UpdateStatus| update_line(status, "0.1.0");
    assert_eq!(line(&UpdateStatus::Unchecked).1, None);
    assert!(
        line(&UpdateStatus::Checking)
            .0
            .to_lowercase()
            .contains("checking")
    );
    assert_eq!(line(&UpdateStatus::Checking).1, None);
    assert!(
        line(&UpdateStatus::UpToDate)
            .0
            .to_lowercase()
            .contains("up to date")
    );
    assert_eq!(line(&UpdateStatus::UpToDate).1, None);

    let available = line(&UpdateStatus::Available {
        version: "0.2.0".into(),
    });
    assert!(available.0.contains("0.2.0"), "{}", available.0);
    assert!(
        available
            .1
            .is_some_and(|b| b.to_lowercase().contains("install"))
    );

    let downloading = line(&UpdateStatus::Downloading {
        version: "0.2.0".into(),
        done: 0,
        total: None,
    });
    assert!(downloading.0.contains("0.2.0"));
    assert_eq!(downloading.1, None, "nothing to press while it downloads");

    let installed = line(&UpdateStatus::Installed {
        version: "0.2.0".into(),
    });
    assert!(
        installed.0.to_lowercase().contains("restart"),
        "{}",
        installed.0
    );
    assert_eq!(installed.1, None);

    let failed = line(&UpdateStatus::Failed("no route to host".into()));
    assert!(failed.0.contains("no route to host"));
    assert!(
        failed
            .1
            .is_some_and(|b| b.to_lowercase().contains("release")),
        "a way to get it by hand"
    );

    let off = line(&UpdateStatus::Off);
    assert!(off.0.to_lowercase().contains("off"), "{}", off.0);
    assert_eq!(off.1, None);

    // A copy Steam installed is updated by Steam (hub card 0429): said so,
    // with nothing to press.
    let steam = line(&UpdateStatus::ByStore {
        store: "Steam".into(),
    });
    assert_eq!(steam.0, "Updates come through Steam");
    assert_eq!(steam.1, None);
}

#[test]
fn the_footer_names_the_company_and_the_links_are_real_addresses() {
    assert!(
        WEBSITE_URL.starts_with("https://fopull.com/?"),
        "{WEBSITE_URL}"
    );
    assert!(REPOSITORY_URL.starts_with("https://github.com/Fopull-LLC/"));
    let layout = welcome_layout(window(), &metrics(), 0, false);
    // The footer is the last thing on the card and the links are in it.
    assert!(within(layout.website, layout.footer));
    assert!(within(layout.repository, layout.footer));
    assert!(layout.footer.y + layout.footer.height <= layout.frame.y + layout.frame.height + 0.01);
}

/// *"make it so theres a progress bar when installing an update"*: while
/// the archive comes down the line says how far, and the slot the offer
/// button occupied holds a bar — full to the fraction when the size is
/// known, and a marching indeterminate one when it is not.
#[test]
fn a_download_in_progress_says_how_far_and_has_a_bar() {
    use fontelle_ui::canvas::update_progress;
    let line = |status: &UpdateStatus| update_line(status, "0.1.0");
    let known = UpdateStatus::Downloading {
        version: "0.2.0".into(),
        done: 3_100_000,
        total: Some(12_400_000),
    };
    let (text, button) = line(&known);
    assert!(text.contains("3.1"), "{text}");
    assert!(text.contains("12.4"), "{text}");
    assert!(text.contains("MB"), "{text}");
    assert_eq!(button, None);
    let fraction = update_progress(&known).expect("a bar while downloading");
    assert!((fraction.unwrap() - 0.25).abs() < 0.01, "{fraction:?}");

    let unknown = UpdateStatus::Downloading {
        version: "0.2.0".into(),
        done: 3_100_000,
        total: None,
    };
    let (text, _) = line(&unknown);
    assert!(text.contains("3.1"), "{text}");
    assert_eq!(update_progress(&unknown), Some(None), "indeterminate");
    assert_eq!(update_progress(&UpdateStatus::UpToDate), None);

    // The bar takes the button's slot: the layout has a rectangle for it.
    let layout = fontelle_ui::canvas::welcome_layout(
        Rect::new(0.0, 0.0, 1200.0, 800.0),
        &metrics(),
        0,
        true,
    );
    assert!(layout.update_button.is_some());
}

// ------------------------------------------------------------- the help icon ---

#[test]
fn the_card_has_a_help_button_in_its_top_corner_and_it_is_pressable() {
    // *"should be accessible from the start screen with a new ? icon"*. In
    // the top right, out of the way of the logo and the list, the size of a
    // row so it reads as a button rather than a stray glyph.
    let l = welcome_layout(window(), &metrics(), 3, true);
    assert!(!l.help.is_empty(), "no help button");
    assert!(within(l.help, l.frame), "the help button is off the card");
    assert!(
        l.help.right() >= l.frame.right() - 40.0,
        "the help button is not in the right-hand corner: {:?} on {:?}",
        l.help,
        l.frame
    );
    assert!(
        l.help.y <= l.frame.y + 40.0,
        "the help button is not at the top: {:?} on {:?}",
        l.help,
        l.frame
    );
    for other in [
        l.logo,
        l.title,
        l.version,
        l.recent_heading,
        l.new_button,
        l.open_button,
    ] {
        assert!(
            !overlaps(l.help, other),
            "the help button is over {other:?}"
        );
    }
    for row in &l.rows {
        assert!(
            !overlaps(l.help, row.frame),
            "the help button is over a recent row"
        );
    }
    let (x, y) = (
        l.help.x + l.help.width / 2.0,
        l.help.y + l.help.height / 2.0,
    );
    assert_eq!(welcome_hit(&l, x, y), Some(WelcomeHit::Help));
}

/// Ty, 2026-10-01: *"please also make the settings menu accessible from
/// the home page."* A gear beside the `?`, the same size, opening the same
/// page the studio's does — the MIDI keyboard and the audio device are the
/// first things a person fixes, often before there is a song.
#[test]
fn the_card_has_a_settings_button_beside_the_help_button() {
    for recent in [0, 3, 12] {
        let l = welcome_layout(window(), &metrics(), recent, true);
        assert!(!l.settings.is_empty(), "no settings button");
        assert!(within(l.settings, l.frame));
        assert!(!overlaps(l.settings, l.help), "on top of the ?");
        assert!(
            (l.settings.y - l.help.y).abs() < 1e-3 && l.settings.right() <= l.help.x,
            "beside the ?, to its left: {:?} {:?}",
            l.settings,
            l.help
        );
        assert!((l.settings.height - l.help.height).abs() < 1e-3);
        assert!(!overlaps(l.settings, l.recent_heading), "over the heading");
        for row in &l.rows {
            assert!(!overlaps(l.settings, row.frame), "over a recent row");
        }
        let (x, y) = (
            l.settings.x + l.settings.width / 2.0,
            l.settings.y + l.settings.height / 2.0,
        );
        assert_eq!(welcome_hit(&l, x, y), Some(WelcomeHit::Settings));
    }
}

/// > *"if you can get the error log that would be helpful" — "where get"*
///
/// The folder the session logs and the crash reports are in, one press from
/// the first thing the program shows — in the footer, with the other two
/// places the card sends you.
#[test]
fn the_logs_folder_is_a_link_in_the_footer_beside_the_other_two() {
    let layout = welcome_layout(window(), &metrics(), 3, true);
    assert!(within(layout.logs, layout.footer), "{:?}", layout.logs);
    assert!(!overlaps(layout.logs, layout.website));
    assert!(!overlaps(layout.logs, layout.repository));
    assert!(layout.logs.x + layout.logs.width <= layout.website.x);
    // And clear of the company line at the footer's left, which is about
    // 240 pixels of text at the chrome's size.
    assert!(
        layout.logs.x >= layout.footer.x + 260.0,
        "{:?}",
        layout.logs
    );
    let (x, y) = centre(layout.logs);
    assert_eq!(welcome_hit(&layout, x, y), Some(WelcomeHit::Logs));
    assert!(
        fontelle_ui::canvas::LOGS_LABEL
            .to_lowercase()
            .contains("logs")
    );
}

/// F46 (`docs/collab-plan.md` §10.2). *Join a shared song* is the third way
/// in, under the other two, and a press on it is its own hit — the window
/// answers it with the code prompt.
#[test]
fn the_join_button_is_the_third_way_in() {
    let layout = welcome_layout(window(), &metrics(), 3, false);
    assert!(!layout.join_button.is_empty());
    assert!(within(layout.join_button, layout.frame));
    assert!(layout.join_button.y > layout.open_button.y, "under Open");
    assert!(layout.open_button.y > layout.new_button.y);
    assert!(!overlaps(layout.join_button, layout.open_button));
    assert!(!overlaps(layout.join_button, layout.footer));
    assert!(!overlaps(layout.message, layout.new_button));
    let (x, y) = centre(layout.join_button);
    assert_eq!(welcome_hit(&layout, x, y), Some(WelcomeHit::Join));
    assert!(fontelle_ui::canvas::JOIN_LABEL.starts_with("Join"));
}

// ------------------------------------------------- Enter picks up the work ---
//
// > *"Every time I log out the instrument resets, this is when I save."*
//
// A launch opens on the start menu over a blank Untitled studio, and
// Escape — the key a person presses to get past a dialog — went into that
// blank studio, playing the factory Grand Piano. Saved work looked lost.
// Enter reopens the last project, and the card says so.

fn recent(name: &str, exists: bool) -> fontelle_ui::document::RecentProject {
    fontelle_ui::document::RecentProject {
        name: name.to_string(),
        path: std::path::PathBuf::from(format!("/songs/{name}")),
        exists,
    }
}

#[test]
fn enter_reopens_the_last_project_and_the_card_says_so() {
    let list = [recent("Night Drive", true), recent("Older", true)];
    assert_eq!(welcome_enter(&list), Some(WelcomeHit::Recent(0)));
    let hint = welcome_hint(&list).expect("a hint");
    assert!(hint.contains("Night Drive"), "{hint}");
    assert!(hint.contains("Enter"), "{hint}");
}

#[test]
fn enter_skips_a_project_that_is_not_there_any_more() {
    let list = [recent("Moved", false), recent("Here", true)];
    assert_eq!(welcome_enter(&list), Some(WelcomeHit::Recent(1)));
    assert!(welcome_hint(&list).unwrap().contains("Here"));
}

#[test]
fn with_nothing_to_reopen_enter_does_nothing_and_says_nothing() {
    assert_eq!(welcome_enter(&[]), None);
    assert_eq!(welcome_hint(&[]), None);
    assert_eq!(welcome_enter(&[recent("Gone", false)]), None);
}

// ------------------------------------------ learning Fontelle (2026-10-01)
//
// `docs/ux-routing-and-learning-plan.md` §5: the tour is *offered on the start
// menu on first launch (a "Learn Fontelle" card; never starting by itself)
// and always reachable from a Learn button there*.

#[test]
fn the_learn_button_is_always_there_below_the_recent_list() {
    use fontelle_ui::canvas::{WelcomeHit, welcome_hit, with_learn};
    let plain = welcome_layout(window(), &metrics(), 20, false);
    let l = with_learn(plain.clone(), &metrics(), false);
    assert!(!l.learn.is_empty());
    assert!(l.learn_card.is_none() && l.learn_dismiss.is_none());
    assert!(l.learn.bottom() <= l.footer.y, "above the footer");
    assert!(l.learn.x >= l.recent_heading.x, "in the right column");
    for row in &l.rows {
        assert!(!row.frame.intersects(&l.learn), "no recent row under it");
    }
    assert!(l.rows.len() <= plain.rows.len());
    let (x, y) = (
        l.learn.x + l.learn.width / 2.0,
        l.learn.y + l.learn.height / 2.0,
    );
    assert_eq!(welcome_hit(&l, x, y), Some(WelcomeHit::Learn));
    assert_eq!(
        welcome_hit(&plain, x, y).filter(|h| *h == WelcomeHit::Learn),
        None
    );
}

#[test]
fn on_first_launch_it_is_a_card_with_a_way_to_say_no() {
    use fontelle_ui::canvas::{WelcomeHit, welcome_hit, with_learn};
    let l = with_learn(
        welcome_layout(window(), &metrics(), 20, false),
        &metrics(),
        true,
    );
    let card = l.learn_card.expect("a card");
    let dismiss = l.learn_dismiss.expect("a no thanks");
    for r in [l.learn, dismiss] {
        assert!(
            r.x >= card.x
                && r.right() <= card.right()
                && r.y >= card.y
                && r.bottom() <= card.bottom()
        );
    }
    assert!(!l.learn.intersects(&dismiss));
    for row in &l.rows {
        assert!(!row.frame.intersects(&card));
    }
    let (x, y) = (
        dismiss.x + dismiss.width / 2.0,
        dismiss.y + dismiss.height / 2.0,
    );
    assert_eq!(welcome_hit(&l, x, y), Some(WelcomeHit::DismissLearn));
}

/// Two sentences fit: how the last run ended **and** that an extension is
/// out of date (Ty, 2026-10-02) were cut off at two rows. The message takes
/// the room between the update line and the buttons, which is most of the
/// column, and still keeps clear of both.
#[test]
fn a_message_of_two_sentences_has_room() {
    for update in [false, true] {
        let layout = welcome_layout(window(), &metrics(), 3, update);
        let row = metrics().row_height;
        assert!(
            layout.message.height >= 4.0 * row,
            "room for four rows: {:?}",
            layout.message
        );
        assert!(layout.message.bottom() <= layout.new_button.y);
        assert!(layout.message.y >= layout.update.bottom());
        if let Some(button) = layout.update_button {
            assert!(!overlaps(layout.message, button));
        }
    }
}

/// > *"i want to give people a good experience"* — and after a crash, the
/// > work it would have taken is offered back on the card
/// > (`docs/plugin-experience-backlog.md` §1).
///
/// The offer is a full-width button just above the ways in, carved out of
/// the message room, so the card does not reflow around it and nothing
/// else moves.
#[test]
fn work_a_crash_would_have_lost_is_offered_above_the_ways_in() {
    use fontelle_ui::canvas::with_recovery;
    let plain = welcome_layout(window(), &metrics(), 3, false);
    assert_eq!(plain.recover_button, None, "nothing to offer, no button");
    assert_eq!(with_recovery(plain.clone(), false), plain);

    let l = with_recovery(plain.clone(), true);
    let button = l.recover_button.expect("the offer");
    assert!(button.bottom() <= l.new_button.y, "above the ways in");
    assert!(
        !overlaps(button, l.message),
        "the message keeps its own room"
    );
    assert!(within(button, l.frame));
    assert_eq!(
        (l.new_button, l.open_button, l.update),
        (plain.new_button, plain.open_button, plain.update),
        "and nothing else moves"
    );
    let (x, y) = (button.x + 4.0, button.y + 4.0);
    assert_eq!(welcome_hit(&l, x, y), Some(WelcomeHit::Recover));
}

// ------------------------------------------------- the launch after an update
//
// Hub card 0620: *"The moment after an update installs is the one time a
// returning user is reading something from us. The 'updated to X' note gets
// a 'What's new' link."*

#[test]
fn the_first_launch_of_a_new_version_says_so_and_offers_whats_new() {
    let since = |status: &UpdateStatus| update_line_since(status, "0.34.0", true);
    for status in [
        UpdateStatus::Unchecked,
        UpdateStatus::Checking,
        UpdateStatus::UpToDate,
        UpdateStatus::Off,
    ] {
        let (line, button) = since(&status);
        assert_eq!(line, "Updated to Fontelle 0.34.0", "{status:?}");
        assert_eq!(button, Some(WHATS_NEW_LABEL), "{status:?}");
    }
    assert_eq!(WHATS_NEW_LABEL, "What's new");
    // Something newer still is news that outranks it, and so is a failure.
    let available = UpdateStatus::Available {
        version: "0.35.0".into(),
    };
    assert_eq!(since(&available), update_line(&available, "0.34.0"));
    let failed = UpdateStatus::Failed("no route to host".into());
    assert_eq!(since(&failed), update_line(&failed, "0.34.0"));
    // And an ordinary launch is exactly what it was.
    for status in [UpdateStatus::UpToDate, UpdateStatus::Unchecked] {
        assert_eq!(
            update_line_since(&status, "0.34.0", false),
            update_line(&status, "0.34.0")
        );
    }
}

// Ty, 2026-11-03: *"lets make it immediately automatically restart after
// finishing installing instead of the user having to read where it says
// restart to use and then do it, ive seen some users just press install
// update and then go on with their day not realizing."*

fn quiet() -> RestartMoment {
    RestartMoment {
        installed: true,
        unsaved: false,
        playing: false,
        recording: false,
        busy: false,
        in_session: false,
        asking: false,
    }
}

#[test]
fn an_installed_update_restarts_at_once_when_nothing_would_be_lost() {
    assert!(update_restart_due(&quiet()));
    assert!(
        !update_restart_due(&RestartMoment {
            installed: false,
            ..quiet()
        }),
        "nothing installed: nothing to restart for"
    );
}

#[test]
fn it_waits_for_any_moment_a_restart_would_cost_something() {
    for (why, moment) in [
        (
            "unsaved",
            RestartMoment {
                unsaved: true,
                ..quiet()
            },
        ),
        (
            "playing",
            RestartMoment {
                playing: true,
                ..quiet()
            },
        ),
        (
            "recording",
            RestartMoment {
                recording: true,
                ..quiet()
            },
        ),
        (
            "a bounce running",
            RestartMoment {
                busy: true,
                ..quiet()
            },
        ),
        (
            "a shared song",
            RestartMoment {
                in_session: true,
                ..quiet()
            },
        ),
        (
            "a prompt open",
            RestartMoment {
                asking: true,
                ..quiet()
            },
        ),
    ] {
        assert!(!update_restart_due(&moment), "{why}");
    }
}

/// Ty, 2026-11-06: *"make the whats new button permenant on the home page"*.
/// It was only offered on a new version's first start menu, in the update
/// row's one slot; now a link under the version says it every time.
#[test]
fn whats_new_is_always_there_under_the_version() {
    for (w, h) in [(1280.0, 720.0), (900.0, 560.0), (640.0, 400.0)] {
        let window = Rect::new(0.0, 0.0, w, h);
        for button in [false, true] {
            let layout = welcome_layout(window, &metrics(), 3, button);
            let link = layout.whats_new;
            assert!(
                !link.is_empty() && within(link, layout.frame),
                "{link:?} at {w}x{h}"
            );
            assert!(
                link.y >= layout.version.y + layout.version.height - 0.01,
                "under the version"
            );
            assert!((link.x - layout.version.x).abs() < 0.01, "lined up with it");
            for other in [layout.logo, layout.title, layout.version, layout.update] {
                assert!(!overlaps(link, other), "{link:?} on {other:?} at {w}x{h}");
            }
            // Still beside the logo: the three lines stand together.
            assert!(link.y + link.height <= layout.logo.y + layout.logo.height + 0.01);
            assert!(layout.title.y >= layout.logo.y - 0.01);
            let (x, y) = centre(link);
            assert_eq!(welcome_hit(&layout, x, y), Some(WelcomeHit::WhatsNew));
        }
    }
}

/// On a new version's first start menu the update row already offers *What's
/// new* as a button; the link steps aside rather than say it twice.
#[test]
fn whats_new_is_said_once_when_the_update_row_offers_it() {
    let layout = welcome_layout(window(), &metrics(), 3, true);
    let (x, y) = centre(layout.whats_new);
    let kept = fontelle_ui::canvas::with_whats_new_link(layout.clone(), true);
    assert_eq!(kept.whats_new, layout.whats_new);
    let aside = fontelle_ui::canvas::with_whats_new_link(layout, false);
    assert!(aside.whats_new.is_empty());
    assert_eq!(welcome_hit(&aside, x, y), None);
}

/// Ty, 2026-11-12: *"put the support fontelle button on the home page of the
/// software when you open it too next to the logs fopull and github source
/// buttons"*.
#[test]
fn support_fontelle_sits_in_the_footer_beside_the_other_links() {
    let layout = welcome_layout(window(), &metrics(), 3, false);
    let link = layout.support_link;
    assert!(!link.is_empty());
    assert_eq!(link.y, layout.logs.y, "on the footer's line");
    assert!(link.right() <= layout.logs.x - 1.0, "left of Logs folder");
    let (x, y) = centre(link);
    assert_eq!(
        welcome_hit(&layout, x, y),
        Some(WelcomeHit::SupportFontelle)
    );
    assert_eq!(fontelle_ui::canvas::SUPPORT_LINK_LABEL, "Support Fontelle");
    // Where the card is too narrow for it beside the company's line, it
    // steps aside rather than run into it.
    let narrow = welcome_layout(Rect::new(0.0, 0.0, 520.0, 400.0), &metrics(), 3, false);
    let text_end = narrow.footer.x + 230.0;
    assert!(narrow.support_link.is_empty() || narrow.support_link.x >= text_end);
}

/// Board report #51 (Ty, 2026-12-03): *"this link
/// (https://fopull.com/roadmap/fontelle/report) add to home page next to
/// support and other links"*.
#[test]
fn report_an_issue_sits_in_the_footer_left_of_support() {
    let layout = welcome_layout(window(), &metrics(), 3, false);
    let link = layout.report_link;
    assert!(!link.is_empty());
    assert_eq!(link.y, layout.support_link.y, "on the footer's line");
    assert!(
        link.right() <= layout.support_link.x - 1.0,
        "left of Support Fontelle"
    );
    let (x, y) = centre(link);
    assert_eq!(welcome_hit(&layout, x, y), Some(WelcomeHit::ReportIssue));
    assert_eq!(fontelle_ui::canvas::REPORT_LINK_LABEL, "Report an issue");
    // Too narrow for it beside the company's line: it steps aside.
    let narrow = welcome_layout(Rect::new(0.0, 0.0, 520.0, 400.0), &metrics(), 3, false);
    let text_end = narrow.footer.x + 230.0;
    assert!(narrow.report_link.is_empty() || narrow.report_link.x >= text_end);
}
