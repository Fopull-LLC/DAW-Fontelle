//! The SoundFont suite's window, drawn (board report #64).
//!
//! A stack of cards, each a layer: a header with the grip, the name (a
//! field — a press puts another preset there), M and S and the bin, then
//! its knobs, then its picture — every sample's loudness averaged from its
//! own start — with the layer's start as a line across it and the samples
//! under it a press away. The Samples page is a row per sample: its name
//! and ranges, its waveform with its own start and loop, its knobs.
//!
//! Every string drawn here is listed by [`suite_strings`], which the window
//! shapes ahead of the frame.

use vello::Scene;

use super::{
    InstrumentChrome, draw_icon, draw_instrument, draw_param_cell, draw_text_clipped, fill_rect,
    fill_rect_rounded, fill_rect_vertical, key_name, mix, stroke_rect_rounded,
};
use crate::canvas::{InstrumentView, SuiteHit, SuiteLayout, SuitePage, SuiteTab};
use crate::document::{SoundfontSuiteView, SuiteLayerView, SuiteZoneView};
use crate::layout::Rect;
use crate::text::Labels;
use crate::theme::{Color, Theme};

pub const ADD_LAYER: &str = "+  Add layer";
pub const BACK_TO_LAYERS: &str = "\u{2039}  Back to layers";
pub const EDIT_SAMPLES: &str = "Click to edit samples  \u{203a}";
const MUTE: &str = "M";
const SOLO: &str = "S";

/// What the suite's window draws.
pub struct SuiteChrome<'a> {
    pub layout: SuiteLayout,
    pub view: &'a SoundfontSuiteView,
    pub controls: &'a InstrumentView,
    pub page: SuitePage,
    pub hover: Option<(usize, usize)>,
    pub active: Option<(usize, usize)>,
    pub hover_hit: Option<SuiteHit>,
    /// The layer being carried by its grip, and where it would land.
    pub carried: Option<u32>,
    pub drop_line: Option<f32>,
    /// The whole panel, on the *All controls* page.
    pub panel: Option<InstrumentChrome<'a>>,
}

fn trail(view: &SoundfontSuiteView, page: SuitePage) -> Option<String> {
    let SuitePage::Samples(id) = page else {
        return None;
    };
    let layer = view.layers.iter().find(|l| l.id == id)?;
    Some(format!(
        "Layers  \u{203a}  {}  \u{b7}  {} samples",
        layer.name,
        layer.zones.len()
    ))
}

fn keys(zone: &SuiteZoneView) -> String {
    let (lo, hi) = zone.keys;
    if lo == hi {
        format!("Key {}", key_name(i32::from(lo)))
    } else {
        format!(
            "Keys {}\u{2013}{}",
            key_name(i32::from(lo)),
            key_name(i32::from(hi))
        )
    }
}

fn vels(zone: &SuiteZoneView) -> String {
    format!("Velocity {}\u{2013}{}", zone.vels.0, zone.vels.1)
}

/// Every string the window draws that the knob grid's loop does not
/// already shape.
pub fn suite_strings(view: &SoundfontSuiteView, page: SuitePage) -> Vec<String> {
    let mut out: Vec<String> = [
        SuiteTab::Layers.label(),
        SuiteTab::Controls.label(),
        ADD_LAYER,
        BACK_TO_LAYERS,
        EDIT_SAMPLES,
        MUTE,
        SOLO,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    out.extend(trail(view, page));
    for layer in &view.layers {
        out.push(layer.name.clone());
        for zone in &layer.zones {
            out.push(zone.name.clone());
            out.push(keys(zone));
            out.push(vels(zone));
        }
    }
    out
}

pub fn draw_soundfont_suite(scene: &mut Scene, theme: &Theme, labels: &Labels, c: &SuiteChrome) {
    let l = &c.layout;
    if l.body.is_empty() {
        return;
    }
    let p = &theme.palette;
    fill_rect_vertical(scene, l.body, 0.0, mix(p.window, p.accent, 0.04), p.window);
    for (tab, r) in &l.tabs {
        let on = c.page.tab() == *tab;
        let hot = c.hover_hit == Some(SuiteHit::Tab(*tab));
        draw_button(scene, theme, labels, *r, tab.label(), on, hot);
    }
    if let Some(panel) = &c.panel {
        draw_instrument(scene, theme, labels, panel);
        return;
    }
    clip(scene, l.view);
    if !l.instrument.is_empty() {
        draw_card_frame(scene, theme, l.instrument, false);
        if let Some(group) = c.controls.groups.first() {
            let name = Rect::new(
                l.instrument.x,
                l.instrument.y + (l.instrument.height - crate::canvas::SUITE_HEADER) / 2.0,
                150.0,
                crate::canvas::SUITE_HEADER,
            );
            draw_heading(scene, theme, labels, name, &group.name);
        }
    }
    for (i, card) in l.cards.iter().enumerate() {
        let Some(layer) = c.view.layers.iter().find(|x| x.id == card.id) else {
            continue;
        };
        draw_layer(scene, theme, labels, c, i + 1, card, layer);
    }
    if !l.add.is_empty() {
        let hot = c.hover_hit == Some(SuiteHit::Add);
        draw_button(scene, theme, labels, l.add, ADD_LAYER, false, hot);
    }
    if let SuitePage::Samples(id) = c.page
        && let Some(layer) = c.view.layers.iter().find(|x| x.id == id)
    {
        let hot = c.hover_hit == Some(SuiteHit::Back);
        draw_button(scene, theme, labels, l.back, BACK_TO_LAYERS, false, hot);
        if let Some(text) = trail(c.view, c.page)
            && let Some(t) = labels.get(&text)
        {
            draw_text_clipped(
                scene,
                t,
                l.trail,
                l.trail.x,
                l.trail.y + (l.trail.height - t.height) / 2.0,
                p.text_muted,
            );
        }
        for (g, row) in l.zones.iter().enumerate() {
            let Some(zone) = layer.zones.iter().find(|z| z.layer == row.layer) else {
                continue;
            };
            draw_zone(scene, theme, labels, c, g, row, zone);
        }
    }
    // The knobs, wherever their cards put them.
    for (g, n, cell) in &l.controls.cells {
        if cell.is_empty() {
            continue;
        }
        let Some(param) = c.controls.param(*g, *n) else {
            continue;
        };
        let hot = c.active == Some((*g, *n));
        let lit = hot || c.hover == Some((*g, *n));
        draw_param_cell(scene, theme, labels, param, *cell, hot, lit);
    }
    if let Some(y) = c.drop_line {
        fill_rect(
            scene,
            Rect::new(l.view.x + 14.0, y - 1.0, l.view.width - 28.0, 2.0),
            p.accent,
        );
    }
    scene.pop_layer();
}

fn clip(scene: &mut Scene, r: Rect) {
    scene.push_layer(
        vello::peniko::Fill::NonZero,
        vello::peniko::BlendMode::default(),
        1.0,
        vello::kurbo::Affine::IDENTITY,
        &vello::kurbo::Rect::new(r.x as f64, r.y as f64, r.right() as f64, r.bottom() as f64),
    );
}

fn draw_card_frame(scene: &mut Scene, theme: &Theme, r: Rect, lifted: bool) {
    let p = &theme.palette;
    let top = if lifted {
        p.selection
    } else {
        mix(p.panel_header, p.accent, 0.04)
    };
    fill_rect_vertical(scene, r, 10.0, top, mix(p.panel_header, p.window, 0.3));
    stroke_rect_rounded(scene, r, 10.0, 1.0, mix(p.border, p.accent, 0.2));
}

fn draw_heading(scene: &mut Scene, theme: &Theme, labels: &Labels, card: Rect, name: &str) {
    let p = &theme.palette;
    let heading = Rect::new(card.x, card.y, card.width, crate::canvas::SUITE_HEADER);
    fill_rect_rounded(
        scene,
        Rect::new(
            heading.x + 12.0,
            heading.y + 10.0,
            4.0,
            heading.height - 18.0,
        ),
        2.0,
        p.accent,
    );
    if let Some(t) = labels.get(name) {
        draw_text_clipped(
            scene,
            t,
            heading,
            heading.x + 24.0,
            heading.y + (heading.height - t.height) / 2.0,
            p.text,
        );
    }
}

fn draw_button(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    r: Rect,
    text: &str,
    on: bool,
    hot: bool,
) {
    if r.is_empty() {
        return;
    }
    let p = &theme.palette;
    let m = &theme.metrics;
    let ground = if on {
        mix(p.panel_header, p.accent, 0.35)
    } else if hot {
        p.selection
    } else {
        p.panel_header
    };
    fill_rect_rounded(scene, r, m.corner_radius, ground);
    stroke_rect_rounded(
        scene,
        r,
        m.corner_radius,
        1.0,
        if on { p.accent } else { p.border },
    );
    if let Some(t) = labels.get(text) {
        draw_text_clipped(
            scene,
            t,
            r,
            r.x + ((r.width - t.width) / 2.0).max(6.0),
            r.y + (r.height - t.height) / 2.0,
            p.text,
        );
    }
}

/// A square header toggle: its letter, lit when it is on.
fn draw_toggle(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    r: Rect,
    letter: &str,
    on: Option<Color>,
    hot: bool,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let ground = match on {
        Some(ink) => ink,
        None if hot => p.selection,
        None => p.window,
    };
    fill_rect_rounded(scene, r, m.corner_radius, ground);
    stroke_rect_rounded(scene, r, m.corner_radius, 1.0, p.border);
    if let Some(t) = labels.get(letter) {
        draw_text_clipped(
            scene,
            t,
            r,
            r.x + (r.width - t.width) / 2.0,
            r.y + (r.height - t.height) / 2.0,
            if on.is_some() { p.window } else { p.text },
        );
    }
}

fn draw_layer(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    c: &SuiteChrome,
    _g: usize,
    card: &crate::canvas::SuiteCard,
    layer: &SuiteLayerView,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    let carried = c.carried == Some(card.id);
    draw_card_frame(scene, theme, card.frame, carried);
    // A muted layer, and one silenced by another's solo, are drawn faded:
    // what is not heard does not shout.
    let any_solo = c.view.layers.iter().any(|l| l.soloed);
    let silent = layer.muted || (any_solo && !layer.soloed);
    // The grip: three short rules.
    let g = card.grip;
    let hot_grip = c.hover_hit == Some(SuiteHit::Grip(card.id));
    for i in 0..3 {
        let y = g.y + g.height / 2.0 + (i as f32 - 1.0) * 4.0;
        fill_rect(
            scene,
            Rect::new(g.x + g.width * 0.2, y.round() - 0.5, g.width * 0.6, 1.5),
            if hot_grip { p.text } else { p.text_muted },
        );
    }
    // The name, a field: a press puts another preset in it.
    let hot_name = c.hover_hit == Some(SuiteHit::Name(card.id));
    fill_rect_rounded(
        scene,
        card.name,
        m.corner_radius,
        if hot_name { p.selection } else { p.window },
    );
    stroke_rect_rounded(scene, card.name, m.corner_radius, 1.0, p.border);
    if let Some(t) = labels.get(&layer.name) {
        draw_text_clipped(
            scene,
            t,
            card.name.inset(4.0),
            card.name.x + 10.0,
            card.name.y + (card.name.height - t.height) / 2.0,
            if silent { p.text_muted } else { p.text },
        );
    }
    let chevron = Rect::new(
        card.name.right() - card.name.height,
        card.name.y,
        card.name.height,
        card.name.height,
    );
    draw_icon(
        scene,
        crate::icon::Icon::Chevron,
        chevron.inset(8.0),
        p.text_muted,
    );
    draw_toggle(
        scene,
        theme,
        labels,
        card.mute,
        MUTE,
        layer.muted.then_some(p.meter_peak),
        c.hover_hit == Some(SuiteHit::Mute(card.id)),
    );
    draw_toggle(
        scene,
        theme,
        labels,
        card.solo,
        SOLO,
        layer.soloed.then_some(p.accent),
        c.hover_hit == Some(SuiteHit::Solo(card.id)),
    );
    if !card.remove.is_empty() {
        let hot = c.hover_hit == Some(SuiteHit::Remove(card.id));
        if hot {
            fill_rect_rounded(scene, card.remove, m.corner_radius, p.selection);
        }
        draw_icon(
            scene,
            crate::icon::Icon::Trash,
            card.remove.inset(5.0),
            if hot { p.text } else { p.text_muted },
        );
    }

    // The picture: every sample from its own start, averaged.
    let pic = card.picture;
    fill_rect_rounded(
        scene,
        pic,
        m.corner_radius,
        mix(p.window, p.panel_header, 0.4),
    );
    let ink = if silent {
        p.text_muted
    } else {
        mix(p.accent, p.text, 0.15)
    };
    draw_envelope(scene, pic.inset(2.0), &layer.overview, ink);
    if layer.span_ms > 0.0 {
        let at = (layer.start_ms / layer.span_ms).clamp(0.0, 1.0);
        let x = pic.x + 2.0 + at * (pic.width - 4.0);
        // What the start skips is shaded, so the line reads as a cut.
        fill_rect(
            scene,
            Rect::new(pic.x, pic.y, x - pic.x, pic.height),
            fade(p.window, 0.45),
        );
        fill_rect(scene, Rect::new(x - 1.0, pic.y, 2.0, pic.height), p.accent);
        fill_rect_rounded(scene, Rect::new(x - 5.0, pic.y, 10.0, 8.0), 2.0, p.accent);
    }
    stroke_rect_rounded(scene, pic, m.corner_radius, 1.0, p.border);
    let hot_edit = c.hover_hit == Some(SuiteHit::Edit(card.id));
    if hot_edit {
        fill_rect_rounded(scene, card.edit, m.corner_radius, p.selection);
    }
    if let Some(t) = labels.get(EDIT_SAMPLES) {
        draw_text_clipped(
            scene,
            t,
            card.edit,
            card.edit.right() - t.width - 8.0,
            card.edit.y + (card.edit.height - t.height) / 2.0,
            if hot_edit { p.text } else { p.text_muted },
        );
    }
}

fn draw_zone(
    scene: &mut Scene,
    theme: &Theme,
    labels: &Labels,
    c: &SuiteChrome,
    _g: usize,
    row: &crate::canvas::SuiteZoneRow,
    zone: &SuiteZoneView,
) {
    let p = &theme.palette;
    let m = &theme.metrics;
    draw_card_frame(scene, theme, row.frame, false);
    let mut y = row.info.y + 4.0;
    for (text, ink) in [
        (zone.name.clone(), p.text),
        (keys(zone), p.text_muted),
        (vels(zone), p.text_muted),
    ] {
        if let Some(t) = labels.get(&text) {
            draw_text_clipped(scene, t, row.info, row.info.x, y, ink);
            y += t.height + 6.0;
        }
    }
    let pic = row.picture;
    let hot = c.hover_hit == Some(SuiteHit::Zone(row.layer));
    fill_rect_rounded(
        scene,
        pic,
        m.corner_radius,
        if hot {
            mix(p.window, p.selection, 0.6)
        } else {
            mix(p.window, p.panel_header, 0.4)
        },
    );
    if let Some((from, to)) = zone.looped {
        let inner = pic.inset(2.0);
        fill_rect(
            scene,
            Rect::new(
                inner.x + from * inner.width,
                inner.y,
                (to - from).max(0.0) * inner.width,
                inner.height,
            ),
            fade(p.accent, 0.12),
        );
    }
    draw_mirrored(
        scene,
        pic.inset(2.0),
        &zone.peaks,
        mix(p.accent, p.text, 0.15),
    );
    let x = pic.x + 2.0 + zone.start.clamp(0.0, 1.0) * (pic.width - 4.0);
    fill_rect(
        scene,
        Rect::new(pic.x, pic.y, x - pic.x, pic.height),
        fade(p.window, 0.45),
    );
    fill_rect(scene, Rect::new(x - 1.0, pic.y, 2.0, pic.height), p.accent);
    fill_rect_rounded(scene, Rect::new(x - 5.0, pic.y, 10.0, 8.0), 2.0, p.accent);
    stroke_rect_rounded(scene, pic, m.corner_radius, 1.0, p.border);
}

/// A loudness line from the bottom: one column per point.
fn draw_envelope(scene: &mut Scene, r: Rect, points: &[f32], ink: Color) {
    if points.is_empty() || r.is_empty() {
        return;
    }
    let w = r.width / points.len() as f32;
    for (i, v) in points.iter().enumerate() {
        let h = v.clamp(0.0, 1.0) * r.height;
        if h < 0.5 {
            continue;
        }
        fill_rect(
            scene,
            Rect::new(r.x + i as f32 * w, r.bottom() - h, w.max(1.0), h),
            ink,
        );
    }
}

/// A waveform mirrored about the middle, one column per peak.
fn draw_mirrored(scene: &mut Scene, r: Rect, peaks: &[f32], ink: Color) {
    if peaks.is_empty() || r.is_empty() {
        return;
    }
    let w = r.width / peaks.len() as f32;
    let mid = r.y + r.height / 2.0;
    for (i, v) in peaks.iter().enumerate() {
        let h = (v.clamp(0.0, 1.0) * r.height / 2.0).max(0.5);
        fill_rect(
            scene,
            Rect::new(r.x + i as f32 * w, mid - h, w.max(1.0), h * 2.0),
            ink,
        );
    }
}

/// `c` at `alpha` of its own opacity.
fn fade(c: Color, alpha: f32) -> Color {
    let [r, g, b, a] = c.0;
    Color([r, g, b, (f32::from(a) * alpha).round() as u8])
}
