//! Key change flags on the arrangement's ruler (board report #59): where a
//! signature flag would be, and — on a bar that has both — just right of
//! the signature's, never over it.

use fontelle_types::{KeyChange, KeyScale, Meter, MeterChange};
use fontelle_ui::canvas::{TimelineView, key_flags, key_pins, meter_flags, timeline_tick_to_x};
use fontelle_ui::layout::Rect;

const GRID: Rect = Rect {
    x: 200.0,
    y: 60.0,
    width: 900.0,
    height: 300.0,
};
const RULER: Rect = Rect {
    x: 200.0,
    y: 40.0,
    width: 900.0,
    height: 20.0,
};

fn view() -> TimelineView {
    TimelineView {
        pixels_per_tick: 0.05,
        ..TimelineView::default()
    }
}

#[test]
fn a_flag_sits_just_right_of_its_bar_line_on_the_ruler() {
    let meter = Meter::new(4, &[]);
    let changes = [KeyChange::new(2, Some(KeyScale::new(2, "minor")))];
    let v = view();
    let flags = key_flags(&v, GRID, RULER, &meter, &changes);
    assert_eq!(flags.len(), 1);
    let (bar, flag) = flags[0];
    assert_eq!(bar, 2);
    let line = timeline_tick_to_x(&v, GRID, meter.tick_of_bar(2));
    assert!(flag.x > line && flag.x < line + 40.0, "{flag:?} {line}");
    assert!(
        flag.intersection(&RULER) == flag,
        "inside the ruler: {flag:?}"
    );
}

#[test]
fn on_a_bar_with_a_signature_change_too_it_stands_beside_it() {
    let meter = Meter::new(4, &[MeterChange::new(2, 3, 4)]);
    let changes = [KeyChange::new(2, None)];
    let v = view();
    let (_, key) = key_flags(&v, GRID, RULER, &meter, &changes)[0];
    let (_, sig) = meter_flags(&v, GRID, RULER, &meter)[0];
    assert!(key.x >= sig.right(), "{key:?} overlaps {sig:?}");
}

#[test]
fn a_flag_off_the_left_is_not_drawn() {
    let meter = Meter::new(4, &[]);
    let changes = [KeyChange::new(1, Some(KeyScale::new(0, "major")))];
    let v = TimelineView {
        scroll_tick: meter.tick_of_bar(20),
        ..view()
    };
    assert!(key_flags(&v, GRID, RULER, &meter, &changes).is_empty());
}

/// As a signature change has (Ty, 2026-10-20: *"add a little marker
/// indicator into the time bar … like a pin"*): the flag sits beside its
/// bar line, so a pin on the line itself says where the change really is.
#[test]
fn a_pin_stands_on_the_bar_line_with_a_leader_to_its_flag() {
    let meter = Meter::new(4, &[]);
    let changes = [KeyChange::new(3, Some(KeyScale::new(9, "minor")))];
    let v = view();
    let pins = key_pins(&v, GRID, RULER, &meter, &changes);
    assert_eq!(pins.len(), 1);
    let (bar, pin) = pins[0];
    assert_eq!(bar, 3);
    let line = timeline_tick_to_x(&v, GRID, meter.tick_of_bar(3));
    assert!((pin.stem.x + pin.stem.width / 2.0 - line).abs() <= 1.0);
    let (_, flag) = key_flags(&v, GRID, RULER, &meter, &changes)[0];
    assert!(
        pin.leader.right() >= flag.x - 1.0,
        "{:?} {flag:?}",
        pin.leader
    );
}
