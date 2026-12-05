//! The start menu: the panel that helps you get where you need to go.
//!
//! > *"you open it it checks for updates and you have the option to upgrade
//! > if theres an update, or open an existing project from your recent
//! > projects or make a new project. this will be the start menu of the
//! > software which is just the panel that helps you get where you need to
//! > go, has the logo, and should also have a section somewhere marking it
//! > as a open source product of Fopull LLC"*
//!
//! One card, centred in the window, drawn over the studio until a choice is
//! made. Two columns: on the left the logo and the name, the version and
//! what the update check found, and the two ways to begin; on the right the
//! projects this machine was last in. Along the bottom, who made it and
//! where to find them.
//!
//! Like every canvas here it is a pure view-model (INVARIANT 2): a layout
//! from a rectangle and a count, a hit from a point, a [`WelcomeHit`] handed
//! back to the window, which asks the host to act. The check itself, the
//! files, the browser — none of that is here.

use crate::document::UpdateStatus;
use crate::layout::Rect;
use crate::theme::Metrics;

/// The company's site — the footer's first link, tagged as the start menu's
/// (hub card 0620).
pub const WEBSITE_URL: &str = "https://fopull.com/?utm_source=fontelle-app&utm_medium=start-menu";
/// The source — the footer's second link.
pub const REPOSITORY_URL: &str = "https://github.com/Fopull-LLC/DAW-Fontelle";

/// The footer's wording. One string, so the layout and the renderer agree
/// on what is being said.
pub const FOOTER_TEXT: &str = "Open source software by Fopull LLC";
pub const WEBSITE_LABEL: &str = "fopull.com";
pub const REPOSITORY_LABEL: &str = "Source on GitHub";
/// The footer's third link: the folder the session logs and crash reports
/// are in (`fontelle_app::logs`), for attaching to a bug report.
pub const LOGS_LABEL: &str = "Logs folder";
/// The footer's support link (Ty, 2026-11-12).
pub const SUPPORT_LINK_LABEL: &str = "Support Fontelle";

/// The footer's report link (board report #51, Ty, 2026-12-03: *"this link
/// (https://fopull.com/roadmap/fontelle/report) add to home page next to
/// support and other links"*).
pub const REPORT_LINK_LABEL: &str = "Report an issue";
pub const NEW_PROJECT_LABEL: &str = "New project";
pub const OPEN_PROJECT_LABEL: &str = "Open a project\u{2026}";
/// The third way in: somebody else's song, by the code they gave you
/// (`docs/collab-plan.md` §10.2).
pub const JOIN_LABEL: &str = "Join a shared song\u{2026}";
pub const RECENT_HEADING: &str = "Recent projects";
pub const NOTHING_RECENT: &str = "Nothing yet \u{2014} make one, or open one.";

/// The card at its widest and tallest; smaller windows get a smaller card.
const CARD_WIDTH: f32 = 880.0;
const CARD_HEIGHT: f32 = 560.0;
/// Between the card and the window's edge.
const MARGIN: f32 = 24.0;
/// Inside the card's edge.
const PADDING: f32 = 24.0;
/// Between the two columns.
const GUTTER: f32 = 32.0;
/// How much of the inner width the left column takes.
const LEFT_SHARE: f32 = 0.45;
/// The logo is a square this big, with the name beside it.
const LOGO: f32 = 96.0;
/// Between the logo and the name.
const LOGO_GAP: f32 = 16.0;
/// The name is drawn at twice the chrome's size; this is the room for it.
pub const TITLE_HEIGHT: f32 = 40.0;
/// A button's height, and the gap between stacked ones.
const BUTTON_HEIGHT: f32 = 32.0;
const BUTTON_GAP: f32 = 8.0;
/// The update button is smaller: it is an offer, not the way in.
const UPDATE_BUTTON_HEIGHT: f32 = 26.0;
const UPDATE_BUTTON_WIDTH: f32 = 150.0;
/// A recent row: the name on one line and the path, small, on the next.
const ROW_HEIGHT: f32 = 40.0;
/// Between things stacked in a column.
const STACK_GAP: f32 = 12.0;
/// The footer's links are fixed-width cells the text is drawn inside.
const WEBSITE_WIDTH: f32 = 80.0;
/// The *What's new* link's width: its words, and a little to spare.
const WHATS_NEW_WIDTH: f32 = 76.0;
const REPOSITORY_WIDTH: f32 = 120.0;
const LOGS_WIDTH: f32 = 80.0;
const SUPPORT_LINK_WIDTH: f32 = 112.0;
const REPORT_LINK_WIDTH: f32 = 104.0;
/// The room the company's line takes at the left of the footer: a link
/// that would start inside it is not placed.
const FOOTER_TEXT_ROOM: f32 = 230.0;
const LINK_GAP: f32 = 16.0;

/// One row of the recent list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecentRow {
    /// The whole row — pressing it opens the project.
    pub frame: Rect,
    /// The × at its right-hand end — pressing it forgets the project.
    pub forget: Rect,
}

/// Where everything on the card is.
#[derive(Debug, Clone, PartialEq)]
pub struct WelcomeLayout {
    /// The card itself.
    pub frame: Rect,
    pub logo: Rect,
    /// The name, beside the logo.
    pub title: Rect,
    /// "Version 0.1.0", under the name.
    pub version: Rect,
    /// *What's new*, a link under the version, on every start menu (Ty,
    /// 2026-11-06: *"make the whats new button permenant on the home
    /// page"*): this version's notes on the site.
    pub whats_new: Rect,
    /// What the update check has to say. Two rows, because "could not check
    /// for updates — no connection" is a sentence and the column is narrow.
    pub update: Rect,
    /// The offer, when there is one: install it, or go to the release page.
    /// While a download is under way the same slot holds the progress bar
    /// — [`update_progress`] says when — so the card does not reflow
    /// between the press and the bar.
    pub update_button: Option<Rect>,
    /// *Recover unsaved work in …*, after a run that did not end cleanly
    /// left a backup worth having — see [`with_recovery`]. Just above the
    /// ways in, carved out of the message room.
    pub recover_button: Option<Rect>,
    /// Two rows above the buttons for what went wrong — a bundle that would
    /// not open, a picker that is not installed. Empty most of the time.
    pub message: Rect,
    pub new_button: Rect,
    pub open_button: Rect,
    /// Join a shared song, under the other two.
    pub join_button: Rect,
    pub recent_heading: Rect,
    /// As many as were asked for and fit; the rest are not drawn.
    pub rows: Vec<RecentRow>,
    /// The line that stands in for an empty list.
    pub empty_recent: Option<Rect>,
    /// The bottom strip: the company line and the two links.
    pub footer: Rect,
    pub website: Rect,
    pub repository: Rect,
    /// The logs folder — "where get", answered.
    pub logs: Rect,
    /// *Support Fontelle*, left of the logs — empty when the card is too
    /// narrow for it beside the company's line.
    pub support_link: Rect,
    /// *Report an issue*, left of *Support Fontelle* — empty, likewise,
    /// when there is no room for it.
    pub report_link: Rect,
    /// The `?` in the top right corner: the keyboard shortcuts page.
    pub help: Rect,
    /// The gear beside it: the settings page. Ty: *"please also make the
    /// settings menu accessible from the home page."*
    pub settings: Rect,
    /// "Learn Fontelle": the tour, always one press away. Empty until
    /// [`with_learn`] places it.
    pub learn: Rect,
    /// On first launch the button sits on a card that says what it is…
    pub learn_card: Option<Rect>,
    /// …with its words here…
    pub learn_text: Option<Rect>,
    /// …and a way to say no.
    pub learn_dismiss: Option<Rect>,
    /// The ASIO credit — Steinberg's logo and the attribution — where ASIO
    /// is offered. See [`with_asio_credit`].
    pub asio_credit: Option<WelcomeCredit>,
    /// *Fontelle is free…*, once, from the tenth launch — see
    /// [`with_support_line`]. The whole line is the link.
    pub support: Option<Rect>,
    /// Its ×.
    pub support_dismiss: Option<Rect>,
}

/// A credit on the card: a mark and the words beside it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WelcomeCredit {
    pub logo: Rect,
    pub text: Rect,
}

/// Lays the card out in `window`, with `recent` rows wanted and an update
/// button or not.
pub fn welcome_layout(
    window: Rect,
    metrics: &Metrics,
    recent: usize,
    update_button: bool,
) -> WelcomeLayout {
    let row = metrics.row_height;
    let width = (window.width - 2.0 * MARGIN).clamp(0.0, CARD_WIDTH);
    let height = (window.height - 2.0 * MARGIN).clamp(0.0, CARD_HEIGHT);
    let frame = Rect::new(
        window.x + (window.width - width) / 2.0,
        window.y + (window.height - height) / 2.0,
        width,
        height,
    );
    let inner = frame.inset(PADDING);

    // The `?`, in the corner the card has nothing else in: the logo is top
    // left and the recent list starts a heading's height down. A row square,
    // so it reads as a button and not a stray glyph.
    let help = Rect::new(inner.right() - row, inner.y, row, row).clamped();
    let settings = Rect::new(help.x - BUTTON_GAP - row, inner.y, row, row).clamped();

    // The footer first, because everything else stops above it.
    let footer = Rect::new(inner.x, inner.y + inner.height - row, inner.width, row);
    let repository = Rect::new(
        footer.x + footer.width - REPOSITORY_WIDTH,
        footer.y,
        REPOSITORY_WIDTH,
        row,
    );
    let website = Rect::new(
        repository.x - LINK_GAP - WEBSITE_WIDTH,
        footer.y,
        WEBSITE_WIDTH,
        row,
    );
    let logs = Rect::new(website.x - LINK_GAP - LOGS_WIDTH, footer.y, LOGS_WIDTH, row);
    let support_x = logs.x - LINK_GAP - SUPPORT_LINK_WIDTH;
    let support_link = if support_x >= footer.x + FOOTER_TEXT_ROOM {
        Rect::new(support_x, footer.y, SUPPORT_LINK_WIDTH, row)
    } else {
        Rect::new(logs.x, footer.y, 0.0, 0.0)
    };
    let report_x = support_link.x - LINK_GAP - REPORT_LINK_WIDTH;
    let report_link = if !support_link.is_empty() && report_x >= footer.x + FOOTER_TEXT_ROOM {
        Rect::new(report_x, footer.y, REPORT_LINK_WIDTH, row)
    } else {
        Rect::new(logs.x, footer.y, 0.0, 0.0)
    };
    let above_footer = footer.y - STACK_GAP;

    // The left column, top down: the logo with the name and version beside
    // it, the update line and its offer; and bottom up: the two ways in.
    let left_width = ((inner.width - GUTTER) * LEFT_SHARE).max(0.0);
    let left = Rect::new(inner.x, inner.y, left_width, above_footer - inner.y);
    let logo = Rect::new(left.x, left.y, LOGO, LOGO);
    let beside = Rect::new(
        logo.x + LOGO + LOGO_GAP,
        logo.y,
        (left.width - LOGO - LOGO_GAP).max(0.0),
        LOGO,
    );
    // The name, the version and *What's new* are stacked and centred on
    // the logo.
    let block = TITLE_HEIGHT + 2.0 * row;
    let title = Rect::new(
        beside.x,
        beside.y + (LOGO - block) / 2.0,
        beside.width,
        TITLE_HEIGHT,
    );
    let version = Rect::new(beside.x, title.y + TITLE_HEIGHT, beside.width, row);
    let whats_new = Rect::new(
        beside.x,
        version.y + row,
        WHATS_NEW_WIDTH.min(beside.width),
        row,
    );
    let update = Rect::new(left.x, logo.y + LOGO + STACK_GAP, left.width, 2.0 * row);
    let update_button = update_button.then(|| {
        Rect::new(
            left.x,
            update.y + update.height + BUTTON_GAP,
            UPDATE_BUTTON_WIDTH.min(left.width),
            UPDATE_BUTTON_HEIGHT,
        )
    });
    let join_button = Rect::new(
        left.x,
        above_footer - BUTTON_HEIGHT,
        left.width,
        BUTTON_HEIGHT,
    );
    let open_button = Rect::new(
        left.x,
        join_button.y - BUTTON_GAP - BUTTON_HEIGHT,
        left.width,
        BUTTON_HEIGHT,
    );
    let new_button = Rect::new(
        left.x,
        open_button.y - BUTTON_GAP - BUTTON_HEIGHT,
        left.width,
        BUTTON_HEIGHT,
    );
    // Three stacked do not fit under the update offer on a short card: New
    // and Open share a row then, side by side, and Join keeps its own.
    let above = update_button.map_or(update.bottom(), |b| b.bottom()) + STACK_GAP;
    let (new_button, open_button) = if new_button.y < above {
        let half = ((left.width - BUTTON_GAP) / 2.0).max(0.0);
        (
            Rect::new(left.x, open_button.y, half, BUTTON_HEIGHT),
            Rect::new(
                left.x + half + BUTTON_GAP,
                open_button.y,
                half,
                BUTTON_HEIGHT,
            ),
        )
    } else {
        (new_button, open_button)
    };
    // Everything between the update line and the buttons: two sentences
    // land here at launch — how the last run ended, and an extension out of
    // date — and two rows cut the second off. The text sits at its foot
    // (`render`), just above the way out, however much room there is.
    let message_bottom = new_button.y - STACK_GAP;
    let message_top = (above).min(message_bottom - 2.0 * row);
    let message = Rect::new(
        left.x,
        message_top,
        left.width,
        (message_bottom - message_top).max(0.0),
    );

    // The right column: a heading, then rows until they would reach the
    // footer.
    let right_x = left.x + left.width + GUTTER;
    let right_width = (inner.x + inner.width - right_x).max(0.0);
    // The heading stops short of the two buttons beside it.
    let recent_heading = Rect::new(
        right_x,
        inner.y,
        (settings.x - BUTTON_GAP - right_x).max(0.0),
        row,
    );
    let rows_top = recent_heading.y + row + BUTTON_GAP;
    let room = (above_footer - rows_top).max(0.0);
    let fit = (room / ROW_HEIGHT).floor() as usize;
    let rows: Vec<RecentRow> = (0..recent.min(fit))
        .map(|i| {
            let frame = Rect::new(
                right_x,
                rows_top + i as f32 * ROW_HEIGHT,
                right_width,
                ROW_HEIGHT,
            );
            let forget = Rect::new(
                frame.x + frame.width - row,
                frame.y + (ROW_HEIGHT - row) / 2.0,
                row,
                row,
            );
            RecentRow { frame, forget }
        })
        .collect();
    let empty_recent = (recent == 0).then(|| Rect::new(right_x, rows_top, right_width, row));

    WelcomeLayout {
        frame,
        logo,
        title,
        version,
        whats_new,
        update,
        update_button,
        recover_button: None,
        message,
        new_button,
        open_button,
        join_button,
        recent_heading,
        rows,
        empty_recent,
        footer,
        website,
        repository,
        logs,
        support_link,
        report_link,
        help,
        settings,
        learn: Rect::ZERO,
        learn_card: None,
        learn_text: None,
        learn_dismiss: None,
        asio_credit: None,
        support: None,
        support_dismiss: None,
    }
}

/// How tall the ASIO credit is on the card.
pub const CREDIT_HEIGHT: f32 = 64.0;

/// Places the ASIO credit (`crate::trademarks`) at the foot of the recent
/// column, above the tour's way in, when `show` — Steinberg's guidelines
/// ask for the logo in a product's credits (§1(e)). The recent rows it
/// would cover are dropped. Call after [`with_learn`].
pub fn with_asio_credit(mut layout: WelcomeLayout, metrics: &Metrics, show: bool) -> WelcomeLayout {
    let _ = metrics;
    if !show {
        return layout;
    }
    let x = layout.recent_heading.x;
    let width = (layout.footer.right() - x).max(0.0);
    let below = if let Some(card) = layout.learn_card {
        card.y
    } else if !layout.learn.is_empty() {
        layout.learn.y
    } else {
        layout.footer.y
    } - STACK_GAP;
    let logo_w = crate::trademarks::asio_logo_width(CREDIT_HEIGHT);
    let logo = Rect::new(x, below - CREDIT_HEIGHT, logo_w, CREDIT_HEIGHT).clamped();
    let text = Rect::new(
        logo.right() + BUTTON_GAP * 2.0,
        logo.y,
        (width - logo_w - BUTTON_GAP * 2.0).max(0.0),
        CREDIT_HEIGHT,
    )
    .clamped();
    layout.rows.retain(|row| row.frame.bottom() <= logo.y);
    layout.asio_credit = Some(WelcomeCredit { logo, text });
    layout
}

/// What the Learn button and the first-launch card say.
pub const LEARN_BUTTON: &str = "Learn Fontelle";
pub const LEARN_OFFER: &str = "New here? A short tour of a small song shows you around.";
pub const LEARN_TAKE: &str = "Take the tour";
pub const LEARN_DISMISS: &str = "No thanks";

/// The *What's new* link under the version, or none (`shown` false) when
/// the update row's button already offers it — said once, not twice.
pub fn with_whats_new_link(mut layout: WelcomeLayout, shown: bool) -> WelcomeLayout {
    if !shown {
        layout.whats_new = Rect::new(layout.whats_new.x, layout.whats_new.y, 0.0, 0.0);
    }
    layout
}

/// Places the tour's way in at the foot of the recent list — a button, or
/// on first launch (`offer`) a card round it with a No thanks. The recent
/// rows it would cover are dropped; the list is a list of shortcuts, and the
/// one somebody new needs most is this.
pub fn with_learn(mut layout: WelcomeLayout, metrics: &Metrics, offer: bool) -> WelcomeLayout {
    let row = metrics.row_height;
    let x = layout.recent_heading.x;
    let width = (layout.footer.right() - x).max(0.0);
    let bottom = layout.footer.y - STACK_GAP;
    if offer {
        let pad = 10.0;
        let height = pad + 2.0 * row + 6.0 + BUTTON_HEIGHT + pad;
        let card = Rect::new(x, bottom - height, width, height);
        let inner = card.inset(pad);
        let text = Rect::new(inner.x, inner.y, inner.width, 2.0 * row);
        let half = ((inner.width - BUTTON_GAP) / 2.0).max(0.0);
        let learn = Rect::new(inner.x, inner.bottom() - BUTTON_HEIGHT, half, BUTTON_HEIGHT);
        let dismiss = Rect::new(learn.right() + BUTTON_GAP, learn.y, half, BUTTON_HEIGHT);
        layout.learn = learn;
        layout.learn_card = Some(card);
        layout.learn_text = Some(text);
        layout.learn_dismiss = Some(dismiss);
    } else {
        layout.learn = Rect::new(
            x,
            bottom - BUTTON_HEIGHT,
            (width * 0.5).max(0.0),
            BUTTON_HEIGHT,
        );
    }
    let top = layout.learn_card.unwrap_or(layout.learn).y - BUTTON_GAP;
    layout.rows.retain(|row| row.frame.bottom() <= top);
    layout
}

/// Places the offer to recover what a crash would have lost, when there is
/// one: a full-width button at the foot of the message room, just above
/// *New project*, the message keeping what is left. Nothing else moves.
pub fn with_recovery(mut layout: WelcomeLayout, offer: bool) -> WelcomeLayout {
    if !offer {
        return layout;
    }
    let button = Rect::new(
        layout.new_button.x,
        layout.new_button.y - STACK_GAP - BUTTON_HEIGHT,
        layout.message.width,
        BUTTON_HEIGHT,
    );
    layout.message.height = (button.y - BUTTON_GAP - layout.message.y).max(0.0);
    layout.recover_button = Some(button);
    layout
}

/// The line the card says once (hub card 0427), exactly as Ty's card has
/// it: the words, then the address, which is drawn as the link it is.
pub const SUPPORT_LINE_LEAD: &str = "Fontelle is free. If it has earned something, ";
pub const SUPPORT_LINE_LINK: &str = "fopull.com/support";
pub const SUPPORT_LINE_TEXT: &str =
    "Fontelle is free. If it has earned something, fopull.com/support";
/// The launch it is first due on. Ty, 2026-11-03 (hub card 0620): the
/// fifth — at the tenth, with 34 installs, it reached almost nobody.
pub const SUPPORT_LINE_LAUNCH: u32 = 5;
/// The least time between two sayings of it: after an update it may be said
/// again, but never within this many days of the last time (hub card 0620).
pub const SUPPORT_LINE_SPACING_DAYS: u32 = 30;

/// The install ping's notice (hub card 0428): said on the first start menu,
/// before anything is sent, with the way to turn it off in it.
pub const PING_LINE_LEAD: &str =
    "Fontelle counts installs with one anonymous ping a day \u{2014} Settings turns it off. ";
pub const PING_LINE_LINK: &str = "What is sent";

/// Which line the start menu's quiet row says. One row, two lines, never
/// both on one launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartLine {
    /// *Fontelle is free…* (hub card 0427).
    Support,
    /// The same words on the first start menu after an update (hub card
    /// 0620), its link counted as the update's.
    AfterUpdate,
    /// What the install ping sends and how to stop it (hub card 0428).
    Ping,
}

impl StartLine {
    pub fn lead(self) -> &'static str {
        match self {
            Self::Support | Self::AfterUpdate => SUPPORT_LINE_LEAD,
            Self::Ping => PING_LINE_LEAD,
        }
    }

    pub fn link(self) -> &'static str {
        match self {
            Self::Support | Self::AfterUpdate => SUPPORT_LINE_LINK,
            Self::Ping => PING_LINE_LINK,
        }
    }

    /// Where a press on the line goes.
    pub fn url(self) -> &'static str {
        match self {
            Self::Support => crate::support::SUPPORT_URL_START_MENU,
            Self::AfterUpdate => crate::support::SUPPORT_URL_UPDATE,
            Self::Ping => crate::support::INSTALL_PING_URL,
        }
    }
}

/// Whether the first start menu after an update says the line: `just_updated`
/// (this launch is a new version's first), the line last said
/// `days_since_said` days ago (`None`: never), with a recovery or unsaved
/// work as [`support_line_due`] has them.
///
/// Hub card 0620: *"the one time a returning user is reading something from
/// us … at most once every 30 days"*. Nothing over the network decides it.
pub fn support_after_update_due(
    just_updated: bool,
    days_since_said: Option<u32>,
    recovering: bool,
    unsaved: bool,
) -> bool {
    just_updated
        && days_since_said.is_none_or(|days| days >= SUPPORT_LINE_SPACING_DAYS)
        && !recovering
        && !unsaved
}

/// Whether the start menu says the line on this launch: the `launches`th,
/// counting this one, with the line `said` before or not, a crash's work
/// being offered back (`recovering`) or a song with `unsaved` changes open.
///
/// Ty: *"accessibility is the product; nothing may nag or gate. The line is
/// a courtesy, said once."* So never before the fifth launch, never twice,
/// and never beside work somebody could lose — a launch like that is not the
/// moment, and the line waits for the next clean one rather than being
/// spent on it.
pub fn support_line_due(launches: u32, said: bool, recovering: bool, unsaved: bool) -> bool {
    launches >= SUPPORT_LINE_LAUNCH && !said && !recovering && !unsaved
}

/// Places the line, when `show`, on its own row just above the footer and
/// across the card — it is a sentence, and half the card would wrap it —
/// with a × at its end. Everything else that stands on the footer (the
/// ways in, the recovery offer, the tour's way in, the ASIO credit) is
/// lifted by that row, and the recent rows they then cover are dropped,
/// as [`with_learn`] drops them. Call last.
pub fn with_support_line(
    mut layout: WelcomeLayout,
    metrics: &Metrics,
    show: bool,
) -> WelcomeLayout {
    if !show {
        return layout;
    }
    let row = metrics.row_height;
    let lift = row + STACK_GAP;
    let line_y = layout.footer.y - STACK_GAP - row;
    let up = |r: &mut Rect| {
        if !r.is_empty() {
            r.y -= lift;
        }
    };
    for r in [
        &mut layout.new_button,
        &mut layout.open_button,
        &mut layout.join_button,
        &mut layout.learn,
    ] {
        up(r);
    }
    for r in [
        &mut layout.recover_button,
        &mut layout.learn_card,
        &mut layout.learn_text,
        &mut layout.learn_dismiss,
    ]
    .into_iter()
    .flatten()
    {
        up(r);
    }
    if let Some(credit) = &mut layout.asio_credit {
        up(&mut credit.logo);
        up(&mut credit.text);
    }
    layout.message.height = (layout.message.height - lift).max(0.0);
    // New and Open stacked may now reach the update offer: side by side on
    // Open's row then, as `welcome_layout` does on a short card.
    let floor = layout
        .update_button
        .map_or(layout.update.bottom(), |b| b.bottom())
        + STACK_GAP;
    if layout.new_button.y < floor && layout.new_button.y != layout.open_button.y {
        let half = ((layout.open_button.width - BUTTON_GAP) / 2.0).max(0.0);
        let y = layout.open_button.y;
        layout.new_button = Rect::new(layout.open_button.x, y, half, BUTTON_HEIGHT);
        layout.open_button = Rect::new(
            layout.open_button.x + half + BUTTON_GAP,
            y,
            half,
            BUTTON_HEIGHT,
        );
        layout.message.height = (layout.recover_button.map_or(layout.new_button.y, |b| b.y)
            - BUTTON_GAP
            - layout.message.y)
            .max(0.0);
    }
    let right_top = [
        layout.learn_card.map(|r| r.y),
        (!layout.learn.is_empty()).then_some(layout.learn.y),
        layout.asio_credit.map(|c| c.logo.y),
        Some(line_y),
    ]
    .into_iter()
    .flatten()
    .fold(f32::INFINITY, f32::min)
        - BUTTON_GAP;
    layout.rows.retain(|r| r.frame.bottom() <= right_top);
    let cross = Rect::new(layout.footer.right() - row, line_y, row, row);
    layout.support = Some(Rect::new(
        layout.footer.x,
        line_y,
        (cross.x - layout.footer.x).max(0.0),
        row,
    ));
    layout.support_dismiss = Some(cross);
    layout
}

/// What a press on the card means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WelcomeHit {
    NewProject,
    OpenProject,
    /// Join a shared song: the code prompt.
    Join,
    /// The `n`th recent row: open it.
    Recent(usize),
    /// The × on the `n`th recent row: forget it.
    Forget(usize),
    /// The update offer — install, or the release page, whichever
    /// [`update_line`] offered.
    Update,
    Website,
    /// *What's new*, under the version: this version's notes on the site.
    WhatsNew,
    Repository,
    /// The logs folder, shown in the file manager.
    Logs,
    /// *Support Fontelle* in the footer: the support page.
    SupportFontelle,
    /// *Report an issue* in the footer: the board's report form.
    ReportIssue,
    /// The `?`: the keyboard shortcuts page.
    Help,
    /// The gear: the settings page.
    Settings,
    /// "Learn Fontelle" / "Take the tour".
    Learn,
    /// "No thanks" on the first-launch card.
    DismissLearn,
    /// Recover what the last run, which did not end cleanly, left in a
    /// backup — see [`with_recovery`].
    Recover,
    /// The support line: its page, in the browser.
    Support,
    /// The support line's ×.
    DismissSupport,
}

/// What Enter does on the card: reopens the newest recent project that is
/// still there. A launch opens on this card over a blank Untitled studio, and
/// the key people press to get past a card — Escape — went into that blank
/// studio, where saved work looked lost: *"Every time I log out the
/// instrument resets, this is when I save."*
pub fn welcome_enter(recent: &[crate::document::RecentProject]) -> Option<WelcomeHit> {
    recent
        .iter()
        .position(|project| project.exists)
        .map(WelcomeHit::Recent)
}

/// The line the card opens with, saying what Enter does — `None` when it
/// does nothing.
pub fn welcome_hint(recent: &[crate::document::RecentProject]) -> Option<String> {
    let WelcomeHit::Recent(index) = welcome_enter(recent)? else {
        return None;
    };
    Some(format!(
        "Enter reopens \u{201c}{}\u{201d}",
        recent[index].name
    ))
}

/// What is under `(x, y)`, if anything is.
pub fn welcome_hit(layout: &WelcomeLayout, x: f32, y: f32) -> Option<WelcomeHit> {
    if layout.support_dismiss.is_some_and(|r| r.contains(x, y)) {
        return Some(WelcomeHit::DismissSupport);
    }
    if layout.support.is_some_and(|r| r.contains(x, y)) {
        return Some(WelcomeHit::Support);
    }
    for (i, row) in layout.rows.iter().enumerate() {
        if row.forget.contains(x, y) {
            return Some(WelcomeHit::Forget(i));
        }
        if row.frame.contains(x, y) {
            return Some(WelcomeHit::Recent(i));
        }
    }
    if layout.new_button.contains(x, y) {
        return Some(WelcomeHit::NewProject);
    }
    if layout.open_button.contains(x, y) {
        return Some(WelcomeHit::OpenProject);
    }
    if layout.join_button.contains(x, y) {
        return Some(WelcomeHit::Join);
    }
    if layout.recover_button.is_some_and(|b| b.contains(x, y)) {
        return Some(WelcomeHit::Recover);
    }
    if layout.update_button.is_some_and(|b| b.contains(x, y)) {
        return Some(WelcomeHit::Update);
    }
    if layout.website.contains(x, y) {
        return Some(WelcomeHit::Website);
    }
    if layout.whats_new.contains(x, y) {
        return Some(WelcomeHit::WhatsNew);
    }
    if layout.repository.contains(x, y) {
        return Some(WelcomeHit::Repository);
    }
    if layout.logs.contains(x, y) {
        return Some(WelcomeHit::Logs);
    }
    if layout.report_link.contains(x, y) {
        return Some(WelcomeHit::ReportIssue);
    }
    if layout.support_link.contains(x, y) {
        return Some(WelcomeHit::SupportFontelle);
    }
    if layout.settings.contains(x, y) {
        return Some(WelcomeHit::Settings);
    }
    if layout.help.contains(x, y) {
        return Some(WelcomeHit::Help);
    }
    if layout.learn.contains(x, y) {
        return Some(WelcomeHit::Learn);
    }
    if layout.learn_dismiss.is_some_and(|r| r.contains(x, y)) {
        return Some(WelcomeHit::DismissLearn);
    }
    None
}

/// The update row's offer on the first launch of a new version.
pub const WHATS_NEW_LABEL: &str = "What's new";

/// [`update_line`], on a launch that may be a new version's first: when it
/// is (`just_updated`) and the check has nothing newer or worse to say, the
/// row says so and offers [`WHATS_NEW_LABEL`] (hub card 0620).
pub fn update_line_since(
    status: &UpdateStatus,
    current: &str,
    just_updated: bool,
) -> (String, Option<&'static str>) {
    match status {
        UpdateStatus::Unchecked
        | UpdateStatus::Checking
        | UpdateStatus::UpToDate
        | UpdateStatus::Off
            if just_updated =>
        {
            (
                format!("Updated to Fontelle {current}"),
                Some(WHATS_NEW_LABEL),
            )
        }
        _ => update_line(status, current),
    }
}

/// What the window knows about this moment, for [`update_restart_due`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RestartMoment {
    /// An update has finished installing in this run.
    pub installed: bool,
    /// The song has changes not yet saved — a knob turned in a plugin's own
    /// window among them.
    pub unsaved: bool,
    pub playing: bool,
    /// Recording, or armed to.
    pub recording: bool,
    /// A bounce running beside the window, or phrases still being sung.
    pub busy: bool,
    /// Hosting or in somebody else's shared song.
    pub in_session: bool,
    /// A prompt, a menu or a question is open: somebody is in the middle of
    /// saying something.
    pub asking: bool,
}

/// Whether the window restarts itself now onto the update it installed.
///
/// Ty, 2026-11-03: *"immediately automatically restart after finishing
/// installing … ive seen some users just press install update and then go
/// on with their day not realizing."* Immediately, then — but a restart is
/// a quit and an open, and it may never cost anything: not unsaved work
/// (and never a save prompt in its place — the question would be an
/// interruption nobody asked for), not a take, not a bounce, not the others
/// in a shared song. Until all of that is clear it waits, and the row goes
/// on saying *restart to use it*; the song reopens after (`relaunch`).
pub fn update_restart_due(moment: &RestartMoment) -> bool {
    let RestartMoment {
        installed,
        unsaved,
        playing,
        recording,
        busy,
        in_session,
        asking,
    } = *moment;
    installed && !(unsaved || playing || recording || busy || in_session || asking)
}

/// The update line's words, and the button's, if there is one to press.
///
/// The button is an *offer*: when a release can be installed it says so,
/// and when the check or the install failed it offers the page instead,
/// because a person who was told "no route to host" still wants a way to
/// get the release by hand. Everything in between — checking, downloading,
/// installed — is a state to read, not one to act on.
pub fn update_line(status: &UpdateStatus, current: &str) -> (String, Option<&'static str>) {
    match status {
        UpdateStatus::Unchecked => (String::new(), None),
        UpdateStatus::Off => (
            "Update check is off \u{2014} see Settings".to_string(),
            None,
        ),
        UpdateStatus::ByStore { store } => (format!("Updates come through {store}"), None),
        UpdateStatus::Checking => ("Checking for updates\u{2026}".to_string(), None),
        UpdateStatus::UpToDate => (format!("Up to date \u{2014} {current} is the latest"), None),
        UpdateStatus::Available { version } => (
            format!("Fontelle {version} is available"),
            Some("Install update"),
        ),
        UpdateStatus::Downloading {
            version,
            done,
            total,
        } => (
            format!(
                "Downloading Fontelle {version}\u{2026} {}",
                transfer_text(*done, *total)
            ),
            None,
        ),
        UpdateStatus::Installed { version } => (
            format!("Fontelle {version} is installed \u{2014} restart to use it"),
            None,
        ),
        // Already a sentence: the host says which half failed and why.
        UpdateStatus::Failed(why) => (why.clone(), Some("Release page")),
    }
}

/// How far the download is, for the bar: `None` when there is no download,
/// `Some(None)` while one runs whose size the server did not say (an
/// indeterminate bar), `Some(Some(fraction))` otherwise.
pub fn update_progress(status: &UpdateStatus) -> Option<Option<f32>> {
    match status {
        UpdateStatus::Downloading { done, total, .. } => Some(transfer_fraction(*done, *total)),
        _ => None,
    }
}

/// `3.1 of 12.4 MB`, or `3.1 MB` when the size is not known.
pub fn transfer_text(done: u64, total: Option<u64>) -> String {
    let mb = |bytes: u64| bytes as f64 / 1_000_000.0;
    match total {
        Some(total) => format!("{:.1} of {:.1} MB", mb(done), mb(total)),
        None => format!("{:.1} MB", mb(done)),
    }
}

/// The fraction done, or `None` when the size is not known.
pub fn transfer_fraction(done: u64, total: Option<u64>) -> Option<f32> {
    total
        .filter(|total| *total > 0)
        .map(|total| (done as f64 / total as f64).clamp(0.0, 1.0) as f32)
}
