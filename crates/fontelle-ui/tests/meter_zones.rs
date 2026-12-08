//! Levels that can be read at a glance (`docs/arranging-feel-round.md` §6).
//!
//! > *"I'd like labeled dB scales beside the mixer meters and markings beside
//! > the faders so I can read both the signal level and the fader setting at a
//! > glance. The meter bars themselves should show when the signal moves into
//! > the yellow or red zone. On the little master meter at the top right, the
//! > peak-hold line looks red at every level."* (a user's report, 2026-12-07)

use fontelle_ui::canvas::{FADER_SCALE_MARKS, MixerView, fader_y_of_db, mixer_layout_view};
use fontelle_ui::document::MixerStrip;
use fontelle_ui::layout::Rect;
use fontelle_ui::theme::Theme;
use fontelle_ui::transport::{
    METER_HOT_DB, METER_SCALE_MARKS, METER_WARN_DB, MeterZone, format_scale_db, meter_fill,
    meter_segments, meter_zone,
};

#[test]
fn the_zones_are_green_then_amber_then_red() {
    assert_eq!(meter_zone(-30.0), MeterZone::Safe);
    assert_eq!(meter_zone(METER_WARN_DB - 0.1), MeterZone::Safe);
    assert_eq!(meter_zone(METER_WARN_DB), MeterZone::Warn);
    assert_eq!(meter_zone(-6.0), MeterZone::Warn);
    assert_eq!(meter_zone(METER_HOT_DB), MeterZone::Hot);
    assert_eq!(meter_zone(0.0), MeterZone::Hot);
    assert_eq!(meter_zone(4.0), MeterZone::Hot);
}

#[test]
fn a_quiet_bar_is_one_green_segment() {
    let parts = meter_segments(-30.0);
    assert_eq!(parts, vec![(0.0, meter_fill(-30.0), MeterZone::Safe)]);
}

#[test]
fn a_bar_into_the_amber_shows_where_it_crossed() {
    let parts = meter_segments(-6.0);
    assert_eq!(
        parts,
        vec![
            (0.0, meter_fill(METER_WARN_DB), MeterZone::Safe),
            (meter_fill(METER_WARN_DB), meter_fill(-6.0), MeterZone::Warn),
        ]
    );
}

#[test]
fn a_hot_bar_shows_all_three() {
    let parts = meter_segments(-1.0);
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[2].2, MeterZone::Hot);
    assert_eq!(parts[2].0, meter_fill(METER_HOT_DB));
    assert_eq!(parts[2].1, meter_fill(-1.0));
    // Contiguous, no gaps and no overlaps.
    assert_eq!(parts[0].1, parts[1].0);
    assert_eq!(parts[1].1, parts[2].0);
}

#[test]
fn silence_draws_nothing() {
    assert!(meter_segments(-90.0).is_empty());
}

#[test]
fn the_amber_is_its_own_colour_in_every_built_in_look() {
    for theme in [Theme::dark_default(), Theme::light_default()] {
        let p = &theme.palette;
        let safe = p.meter_zone(MeterZone::Safe);
        let warn = p.meter_zone(MeterZone::Warn);
        let hot = p.meter_zone(MeterZone::Hot);
        assert_eq!(safe, p.meter);
        assert_eq!(hot, p.meter_peak);
        assert_ne!(warn, safe);
        assert_ne!(warn, hot);
        // Amber: more red than blue, and green not far behind the red.
        let [r, g, b, _] = warn.0;
        assert!(r > b && g > b, "{warn:?} is not a yellow");
    }
}

#[test]
fn the_meter_scale_reads_from_zero_down_to_the_floor() {
    assert_eq!(METER_SCALE_MARKS.first(), Some(&0.0));
    assert!(METER_SCALE_MARKS.windows(2).all(|w| w[0] > w[1]));
    assert!(METER_SCALE_MARKS.contains(&METER_WARN_DB));
    for db in METER_SCALE_MARKS {
        assert!((0.0..=1.0).contains(&meter_fill(*db)));
    }
}

#[test]
fn scale_labels_are_short_and_signed_above_zero() {
    assert_eq!(format_scale_db(0.0), "0");
    assert_eq!(format_scale_db(-12.0), "-12");
    assert_eq!(format_scale_db(6.0), "+6");
}

#[test]
fn the_fader_marks_include_unity_and_both_ends() {
    assert!(FADER_SCALE_MARKS.contains(&0.0));
    assert!(FADER_SCALE_MARKS.contains(&fontelle_ui::canvas::MAX_FADER_DB));
    let fader = Rect::new(0.0, 0.0, 16.0, 200.0);
    // Top to bottom, never two marks on one pixel.
    let ys: Vec<f32> = FADER_SCALE_MARKS
        .iter()
        .map(|db| fader_y_of_db(fader, *db))
        .collect();
    assert!(ys.windows(2).all(|w| w[1] - w[0] >= 8.0), "{ys:?}");
}

fn inside(a: Rect, b: Rect) -> bool {
    a.x >= b.x && a.y >= b.y && a.right() <= b.right() && a.bottom() <= b.bottom()
}

fn strips() -> Vec<MixerStrip> {
    let strip = |name: &str, master| MixerStrip {
        name: name.to_string(),
        gain_db: 0.0,
        pan: 0.0,
        mute: false,
        solo: false,
        is_master: master,
        color: [0x4f, 0x8f, 0xd0, 0xff],
        inserts: Vec::new(),
        sends: Vec::new(),
    };
    vec![strip("Track 1", false), strip("Master", true)]
}

#[test]
fn a_strip_has_room_for_both_scales_beside_its_fader_and_meter() {
    let theme = Theme::dark_default();
    let l = mixer_layout_view(
        Rect::new(10.0, 40.0, 900.0, 420.0),
        &theme.metrics,
        &strips(),
        0,
        None,
        MixerView::default(),
    );
    for s in l.strips.iter().chain(l.master.iter()) {
        assert!(
            !s.meter_scale.is_empty(),
            "a meter scale on strip {}",
            s.index
        );
        assert!(
            !s.fader_scale.is_empty(),
            "fader marks on strip {}",
            s.index
        );
        assert!(s.meter_scale.x >= s.meter.right(), "right of the meter");
        assert!(s.fader_scale.right() <= s.fader.x, "left of the fader");
        assert!(inside(s.meter_scale, s.frame));
        assert!(inside(s.fader_scale, s.frame));
        // As tall as what they measure, so a mark lines up with its level.
        assert_eq!(s.meter_scale.y, s.meter.y);
        assert_eq!(s.meter_scale.height, s.meter.height);
        assert_eq!(s.fader_scale.y, s.fader.y);
        assert_eq!(s.fader_scale.height, s.fader.height);
    }
}

#[test]
fn a_narrow_strip_gives_up_the_scales_before_the_fader() {
    let theme = Theme::dark_default();
    let l = mixer_layout_view(
        Rect::new(10.0, 40.0, 900.0, 420.0),
        &theme.metrics,
        &strips(),
        0,
        None,
        MixerView {
            strip_width: fontelle_ui::canvas::MIN_STRIP_WIDTH,
            ..MixerView::default()
        },
    );
    for s in &l.strips {
        assert!(!s.fader.is_empty());
        assert!(!s.meter.is_empty());
        assert!(!s.meter_scale.intersects(&s.meter));
        assert!(!s.fader_scale.intersects(&s.fader));
    }
}
