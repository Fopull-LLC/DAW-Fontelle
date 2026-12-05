//! A one-time invitation to the beta channel for people who keep coming
//! back (Ty, 2026-12-04: *"make a popup for users who are actively using
//! fontelle if they dont have beta updates on but they actively use the
//! program a lot / come back multiple times, show a one time popup … asking
//! if they want to get beta updates to get new features ahead of time but
//! warn that they may be more unstable … making it only happen once and to
//! ppl who have come back to the program multiple times"*).
//!
//! "Come back" is counted in **days**, not launches: five launches in one
//! afternoon of crashes is not someone who uses the program a lot.

mod common;

use fontelle_app::Session;
use fontelle_app::settings::Settings;
use fontelle_ui::document::StudioHost;

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "fontelle-beta-invite-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn session_at(settings: &std::path::Path) -> Session {
    common::a_session_for(common::a_clip_project(2)).with_settings_path(settings.to_path_buf())
}

fn is_invite(session: &Session) -> bool {
    session
        .session_question()
        .is_some_and(|q| q.lines.join(" ").to_lowercase().contains("beta"))
}

/// Launches on `days`, one each, as `main` makes them.
fn launch_on(session: &mut Session, days: impl IntoIterator<Item = u32>) {
    for day in days {
        session.count_launch_on_day(day);
    }
}

#[test]
fn many_launches_on_one_day_are_not_coming_back() {
    let dir = scratch("one-day");
    let mut session = session_at(&dir.join("settings.json"));
    launch_on(&mut session, [500; 12]);
    assert!(!is_invite(&session), "one busy day is not regular use");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_fifth_day_back_asks_once_and_warns_it_is_less_stable() {
    let dir = scratch("fifth");
    let mut session = session_at(&dir.join("settings.json"));
    launch_on(&mut session, [500, 501, 503, 510]);
    assert!(!is_invite(&session), "four days is not yet");
    launch_on(&mut session, [511]);
    let question = session.session_question().expect("the fifth day asks");
    let said = question.lines.join(" ").to_lowercase();
    assert!(said.contains("beta"), "{said}");
    assert!(
        said.contains("stable") || said.contains("rough"),
        "it warns what a beta is: {said}"
    );
    assert_eq!(question.buttons.len(), 2, "{:?}", question.buttons);
    assert_eq!(
        question.default, 1,
        "Enter or Escape is the safe answer: no"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn yes_turns_on_beta_updates_and_it_is_never_asked_again() {
    let dir = scratch("yes");
    let path = dir.join("settings.json");
    let mut session = session_at(&path);
    launch_on(&mut session, 600..605);
    assert!(is_invite(&session));
    session.answer_session_question(0).unwrap();
    assert!(!is_invite(&session), "answered, gone");
    let (settings, _) = Settings::load_from(&path);
    assert!(settings.beta_updates, "written down at once");

    let mut later = session_at(&path);
    launch_on(&mut later, 605..640);
    assert!(!is_invite(&later));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn no_thanks_leaves_it_off_and_it_is_never_asked_again() {
    let dir = scratch("no");
    let path = dir.join("settings.json");
    let mut session = session_at(&path);
    launch_on(&mut session, 700..705);
    assert!(is_invite(&session));
    session.answer_session_question(1).unwrap();
    assert!(!is_invite(&session));
    let (settings, _) = Settings::load_from(&path);
    assert!(!settings.beta_updates);

    let mut later = session_at(&path);
    launch_on(&mut later, 705..760);
    assert!(!is_invite(&later), "once is the most it is ever asked");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn someone_already_on_beta_is_never_asked() {
    let dir = scratch("already");
    let path = dir.join("settings.json");
    let settings = Settings {
        beta_updates: true,
        ..Default::default()
    };
    std::fs::write(&path, settings.to_json()).unwrap();
    let mut session = session_at(&path);
    launch_on(&mut session, 800..820);
    assert!(!is_invite(&session));
    std::fs::remove_dir_all(&dir).ok();
}

/// Seen on `:99`, 2026-12-04: the invitation came due at launch, while the
/// start menu was up — which draws no session card — and every click on
/// the start menu went to the card nobody could see. A question waits for
/// the studio; the start menu stays the start menu.
#[test]
fn the_invitation_waits_for_the_studio_and_never_blocks_the_start_menu() {
    let dir = scratch("start-menu");
    let mut session = session_at(&dir.join("settings.json"));
    launch_on(&mut session, 900..905);
    assert!(is_invite(&session), "due");
    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 800),
    );
    w.open_welcome();
    w.idle(std::time::Duration::from_millis(20));
    assert!(
        w.question().is_none(),
        "no card is up over a start menu that cannot draw it"
    );
    // Out of it, as New project or a recent song takes you (not pressed
    // here: with no projects folder New project asks for one in the
    // desktop's own picker, which a test has no screen for).
    w.leave_welcome();
    w.idle(std::time::Duration::from_millis(20));
    let card = w.question().expect("and in the studio the card is up");
    assert!(card.lines.join(" ").to_lowercase().contains("beta"));
    std::fs::remove_dir_all(&dir).ok();
}
