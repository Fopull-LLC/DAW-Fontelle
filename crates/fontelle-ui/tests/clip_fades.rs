//! Fade handles on an audio clip's block (TDD §15.2).
//!
//! Reported from using the window:
//!
//! > *"you can manually (like fl studios clip fades) drag in from the start
//! > or end of an audio clip to create a clip fade thats just a volume fade
//! > from 0 to 1 and you can bend the control node to bend the curve like fl
//! > studios too, the fade length being however long you drag the fade in
//! > for on the clip. implement this seamlessly so it behaives nearly
//! > identically."*
//!
//! FL's anatomy, kept: a handle at each **top corner** of an audio block.
//! Drag the left one rightwards and the clip fades in over the distance
//! dragged; drag the right one leftwards and it fades out. With a fade in
//! place the handle sits where the fade ends, and a **node** appears at the
//! midpoint of the curve — drag it down and the fade holds back before
//! rising, up and it comes in early. The curve drawn on the block is the
//! shape the player uses.
//!
//! Everything here is geometry and gestures; the host turns a fraction of
//! the block into frames of the file (`fontelle-app/tests/clip_fades.rs`).

use fontelle_model::Arena;
use fontelle_types::{ClipId, PPQN, Tick};
use fontelle_ui::canvas::{
    ArrangeEdit, ClipPart, FadeEnd, MouseButton, Timeline, TimelineHit, TimelineView, clip_bands,
    clip_rect, fade_anatomy, fade_curve, timeline_hit, timeline_layout,
};
use fontelle_ui::document::{AudioPreview, ClipInfo, ClipKind};
use fontelle_ui::layout::Rect;
use fontelle_ui::theme::Theme;

const BAR: Tick = PPQN * 4;

fn view() -> TimelineView {
    TimelineView {
        pixels_per_tick: 0.05,
        lane_height: 60.0,
        ..TimelineView::default()
    }
}

fn layout() -> fontelle_ui::canvas::TimelineLayout {
    timeline_layout(
        Rect::new(0.0, 0.0, 1200.0, 300.0),
        &Theme::dark_default().metrics,
    )
}

fn a_clip(kind: ClipKind, fade_in: f32, fade_out: f32) -> ClipInfo {
    let mut arena: Arena<ClipId, ()> = Arena::default();
    ClipInfo {
        id: arena.insert(()),
        lane: 0,
        start: BAR,
        length: BAR * 2,
        name: "Take".to_string(),
        muted: false,
        open: false,
        color: [0x4f, 0x8f, 0xd0, 0xff],
        loop_length: None,
        kind,
        curve: Vec::new(),
        notes: Vec::new(),
        audio: AudioPreview {
            peaks: vec![(-0.5, 0.5); 64].into(),
            fade_in,
            fade_out,
            ..AudioPreview::default()
        },
        prefab: None,
    }
}

fn block_of(clip: &ClipInfo) -> Rect {
    clip_rect(&view(), layout().grid, clip)
}

fn centre(r: Rect) -> (f32, f32) {
    (r.x + r.width / 2.0, r.y + r.height / 2.0)
}

fn hit(clips: &[ClipInfo], x: f32, y: f32) -> TimelineHit {
    timeline_hit(&view(), &layout(), clips, x, y)
}

// -------------------------------------------------------------- anatomy ---

#[test]
fn an_audio_block_has_a_fade_handle_at_each_top_corner() {
    let clip = a_clip(ClipKind::Audio, 0.0, 0.0);
    let block = block_of(&clip);
    let (header, _) = clip_bands(block);
    let anatomy = fade_anatomy(block, &clip).expect("an audio block has fades");
    assert!(
        (anatomy.handle_in.x - block.x).abs() < 0.01,
        "the in handle is at the left edge"
    );
    assert!(
        (anatomy.handle_out.right() - block.right()).abs() < 0.01,
        "the out handle is at the right edge"
    );
    for handle in [anatomy.handle_in, anatomy.handle_out] {
        assert!(handle.y >= header.y - 0.01 && handle.bottom() <= header.bottom() + 0.01);
        assert!(handle.width > 0.0 && handle.height > 0.0);
    }
    // No fade, no node.
    assert!(anatomy.node_in.is_none());
    assert!(anatomy.node_out.is_none());
}

#[test]
fn only_an_audio_block_has_fades() {
    for kind in [ClipKind::Notes, ClipKind::Automation] {
        let clip = a_clip(kind, 0.0, 0.0);
        assert!(
            fade_anatomy(block_of(&clip), &clip).is_none(),
            "{kind:?} grew fade handles"
        );
    }
}

#[test]
fn with_a_fade_in_place_the_handle_sits_where_the_fade_ends() {
    let clip = a_clip(ClipKind::Audio, 0.5, 0.25);
    let block = block_of(&clip);
    let anatomy = fade_anatomy(block, &clip).unwrap();
    let (x_in, _) = centre(anatomy.handle_in);
    assert!(
        (x_in - (block.x + block.width * 0.5)).abs() < 1.0,
        "in handle at {x_in}"
    );
    let (x_out, _) = centre(anatomy.handle_out);
    assert!(
        (x_out - (block.right() - block.width * 0.25)).abs() < 1.0,
        "out handle at {x_out}"
    );
}

#[test]
fn a_fade_has_a_node_at_the_midpoint_of_its_curve() {
    let clip = a_clip(ClipKind::Audio, 0.5, 0.0);
    let block = block_of(&clip);
    let (_, content) = clip_bands(block);
    let anatomy = fade_anatomy(block, &clip).unwrap();
    let node = anatomy.node_in.expect("a fade has a node");
    let (x, y) = centre(node);
    // Halfway along the fade, and — unbent — halfway up the content band.
    assert!(
        (x - (block.x + block.width * 0.25)).abs() < 1.0,
        "node at x {x}"
    );
    assert!(
        (y - (content.bottom() - content.height * 0.5)).abs() < 1.0,
        "node at y {y}"
    );
    assert!(anatomy.node_out.is_none());
}

#[test]
fn a_bent_fade_puts_its_node_where_the_curve_is() {
    let mut clip = a_clip(ClipKind::Audio, 0.5, 0.0);
    clip.audio.fade_in_tension = 0.8;
    let block = block_of(&clip);
    let (_, content) = clip_bands(block);
    let node = fade_anatomy(block, &clip).unwrap().node_in.unwrap();
    let (_, y) = centre(node);
    // Held back: the midpoint gain is under a half, so the node is lower.
    assert!(
        y > content.bottom() - content.height * 0.5 + 1.0,
        "node at y {y}"
    );
}

// ------------------------------------------------------------ the curve ---

#[test]
fn the_curve_runs_from_silence_at_the_corner_to_full_where_the_fade_ends() {
    let clip = a_clip(ClipKind::Audio, 0.5, 0.0);
    let block = block_of(&clip);
    let (_, content) = clip_bands(block);
    let points = fade_curve(block, &clip, FadeEnd::In);
    assert!(points.len() >= 8, "a curve needs points to be a curve");
    let first = points[0];
    let last = *points.last().unwrap();
    assert!((first.0 - content.x).abs() < 0.01 && (first.1 - content.bottom()).abs() < 0.01);
    assert!(
        (last.0 - (content.x + content.width * 0.5)).abs() < 0.5
            && (last.1 - content.y).abs() < 0.01
    );
    // Rising all the way: x grows, y shrinks.
    for pair in points.windows(2) {
        assert!(pair[1].0 >= pair[0].0 && pair[1].1 <= pair[0].1 + 1e-4);
    }
}

#[test]
fn the_out_curve_is_the_mirror_and_a_clip_with_no_fade_has_no_curve() {
    let clip = a_clip(ClipKind::Audio, 0.0, 0.5);
    let block = block_of(&clip);
    let (_, content) = clip_bands(block);
    assert!(fade_curve(block, &clip, FadeEnd::In).is_empty());
    let points = fade_curve(block, &clip, FadeEnd::Out);
    let first = points[0];
    let last = *points.last().unwrap();
    assert!((first.0 - (content.right() - content.width * 0.5)).abs() < 0.5);
    assert!(
        (first.1 - content.y).abs() < 0.01,
        "full where the fade starts"
    );
    assert!((last.0 - content.right()).abs() < 0.01 && (last.1 - content.bottom()).abs() < 0.01);
}

#[test]
fn the_curve_bends_with_the_tension() {
    let plain = a_clip(ClipKind::Audio, 0.5, 0.0);
    let mut held = a_clip(ClipKind::Audio, 0.5, 0.0);
    held.audio.fade_in_tension = 0.8;
    let block = block_of(&plain);
    let a = fade_curve(block, &plain, FadeEnd::In);
    let b = fade_curve(block, &held, FadeEnd::In);
    let mid = a.len() / 2;
    assert!(
        b[mid].1 > a[mid].1,
        "the held-back curve is lower in the middle"
    );
}

// -------------------------------------------------------------- hits ---

#[test]
fn the_corners_of_an_audio_block_are_its_fade_handles_and_the_rest_is_as_before() {
    let clip = a_clip(ClipKind::Audio, 0.0, 0.0);
    let clips = vec![clip.clone()];
    let block = block_of(&clip);
    let (header, content) = clip_bands(block);
    let anatomy = fade_anatomy(block, &clip).unwrap();
    let (x, y) = centre(anatomy.handle_in);
    assert_eq!(
        hit(&clips, x, y),
        TimelineHit::Clip(clip.id, ClipPart::FadeHandle(FadeEnd::In))
    );
    let (x, y) = centre(anatomy.handle_out);
    assert_eq!(
        hit(&clips, x, y),
        TimelineHit::Clip(clip.id, ClipPart::FadeHandle(FadeEnd::Out))
    );
    // The grip is still the right edge — below the caption band.
    let (_, cy) = centre(content);
    assert_eq!(
        hit(&clips, block.right() - 2.0, cy),
        TimelineHit::Clip(clip.id, ClipPart::RightEdge)
    );
    // And the middle of the caption is the body.
    let (hx, hy) = centre(header);
    assert_eq!(
        hit(&clips, hx, hy),
        TimelineHit::Clip(clip.id, ClipPart::Body)
    );
}

#[test]
fn a_fades_node_is_hit_before_the_body() {
    let clip = a_clip(ClipKind::Audio, 0.5, 0.0);
    let clips = vec![clip.clone()];
    let node = fade_anatomy(block_of(&clip), &clip)
        .unwrap()
        .node_in
        .unwrap();
    let (x, y) = centre(node);
    assert_eq!(
        hit(&clips, x, y),
        TimelineHit::Clip(clip.id, ClipPart::FadeNode(FadeEnd::In))
    );
}

#[test]
fn a_note_blocks_corners_are_never_a_fade() {
    // A part has no fades. Its top-left corner is its front grip since parts
    // trim from the front (2026-12-04, *"left-edge clip drags"*), and is
    // never a fade's corner.
    let clip = a_clip(ClipKind::Notes, 0.0, 0.0);
    let clips = vec![clip.clone()];
    let block = block_of(&clip);
    assert_eq!(
        hit(&clips, block.x + 2.0, block.y + 2.0),
        TimelineHit::Clip(clip.id, ClipPart::LeftEdge)
    );
    assert_eq!(
        hit(&clips, block.x + block.width / 2.0, block.y + 2.0),
        TimelineHit::Clip(clip.id, ClipPart::Body)
    );
}

// ----------------------------------------------------------- gestures ---

fn press_at(timeline: &mut Timeline, clips: &[ClipInfo], x: f32, y: f32) -> Vec<ArrangeEdit> {
    timeline.press(MouseButton::Left, x, y, &layout(), clips)
}

fn drag_to(timeline: &mut Timeline, clips: &[ClipInfo], x: f32, y: f32) -> Vec<ArrangeEdit> {
    timeline.drag(x, y, &layout(), clips)
}

#[test]
fn dragging_the_in_handle_fades_the_clip_in_over_the_distance_dragged() {
    let clip = a_clip(ClipKind::Audio, 0.0, 0.0);
    let clips = vec![clip.clone()];
    let block = block_of(&clip);
    let anatomy = fade_anatomy(block, &clip).unwrap();
    let (x, y) = centre(anatomy.handle_in);
    let mut timeline = Timeline::new(view());
    assert!(
        press_at(&mut timeline, &clips, x, y).is_empty(),
        "a press moves nothing yet"
    );

    let edits = drag_to(&mut timeline, &clips, block.x + block.width * 0.25, y);
    assert_eq!(edits.len(), 1);
    let ArrangeEdit::SetFade {
        clip: id,
        end,
        fraction,
    } = edits[0]
    else {
        panic!("asked for {edits:?}");
    };
    assert_eq!(id, clip.id);
    assert_eq!(end, FadeEnd::In);
    assert!((fraction - 0.25).abs() < 0.01, "fraction {fraction}");
}

#[test]
fn dragging_the_out_handle_measures_the_fade_from_the_end() {
    let clip = a_clip(ClipKind::Audio, 0.0, 0.0);
    let clips = vec![clip.clone()];
    let block = block_of(&clip);
    let anatomy = fade_anatomy(block, &clip).unwrap();
    let (x, y) = centre(anatomy.handle_out);
    let mut timeline = Timeline::new(view());
    press_at(&mut timeline, &clips, x, y);
    let edits = drag_to(&mut timeline, &clips, block.right() - block.width * 0.4, y);
    let ArrangeEdit::SetFade { end, fraction, .. } = edits[0] else {
        panic!("asked for {edits:?}");
    };
    assert_eq!(end, FadeEnd::Out);
    assert!((fraction - 0.4).abs() < 0.01, "fraction {fraction}");
}

#[test]
fn a_fade_dragged_past_the_block_is_the_whole_block_and_dragged_back_out_is_none() {
    let clip = a_clip(ClipKind::Audio, 0.0, 0.0);
    let clips = vec![clip.clone()];
    let block = block_of(&clip);
    let (x, y) = centre(fade_anatomy(block, &clip).unwrap().handle_in);
    let mut timeline = Timeline::new(view());
    press_at(&mut timeline, &clips, x, y);
    let edits = drag_to(&mut timeline, &clips, block.right() + 200.0, y);
    let ArrangeEdit::SetFade { fraction, .. } = edits[0] else {
        panic!()
    };
    assert_eq!(fraction, 1.0);
    let edits = drag_to(&mut timeline, &clips, block.x - 200.0, y);
    let ArrangeEdit::SetFade { fraction, .. } = edits[0] else {
        panic!()
    };
    assert_eq!(fraction, 0.0);
}

#[test]
fn a_stationary_pointer_asks_for_nothing_new_while_fading() {
    // The trap this codebase keeps falling into, checked here too.
    let clip = a_clip(ClipKind::Audio, 0.0, 0.0);
    let clips = vec![clip.clone()];
    let block = block_of(&clip);
    let (x, y) = centre(fade_anatomy(block, &clip).unwrap().handle_in);
    let mut timeline = Timeline::new(view());
    press_at(&mut timeline, &clips, x, y);
    let to = block.x + block.width * 0.3;
    assert_eq!(drag_to(&mut timeline, &clips, to, y).len(), 1);
    for _ in 0..3 {
        assert!(drag_to(&mut timeline, &clips, to, y).is_empty());
    }
    timeline.release();
    assert!(
        drag_to(&mut timeline, &clips, to + 50.0, y).is_empty(),
        "released"
    );
}

#[test]
fn dragging_the_node_down_holds_the_fade_back_and_up_brings_it_forward() {
    let clip = a_clip(ClipKind::Audio, 0.5, 0.0);
    let clips = vec![clip.clone()];
    let block = block_of(&clip);
    let (_, content) = clip_bands(block);
    let node = fade_anatomy(block, &clip).unwrap().node_in.unwrap();
    let (x, y) = centre(node);
    let mut timeline = Timeline::new(view());
    assert!(press_at(&mut timeline, &clips, x, y).is_empty());

    let low = content.bottom() - content.height * 0.2;
    let edits = drag_to(&mut timeline, &clips, x, low);
    let ArrangeEdit::SetFadeTension {
        clip: id,
        end,
        tension,
    } = edits[0]
    else {
        panic!("asked for {edits:?}");
    };
    assert_eq!(id, clip.id);
    assert_eq!(end, FadeEnd::In);
    assert!(
        (0.0..=1.0).contains(&tension) && tension > 0.0,
        "tension {tension}"
    );

    let high = content.bottom() - content.height * 0.8;
    let edits = drag_to(&mut timeline, &clips, x, high);
    let ArrangeEdit::SetFadeTension { tension, .. } = edits[0] else {
        panic!()
    };
    assert!((-1.0..0.0).contains(&tension), "tension {tension}");

    // Back to the middle is straight again.
    let mid = content.bottom() - content.height * 0.5;
    let edits = drag_to(&mut timeline, &clips, x, mid);
    let ArrangeEdit::SetFadeTension { tension, .. } = edits[0] else {
        panic!()
    };
    assert!(tension.abs() < 0.02, "tension {tension}");
}

#[test]
fn a_stationary_pointer_asks_for_nothing_new_while_bending() {
    let clip = a_clip(ClipKind::Audio, 0.5, 0.0);
    let clips = vec![clip.clone()];
    let block = block_of(&clip);
    let (_, content) = clip_bands(block);
    let (x, y) = centre(fade_anatomy(block, &clip).unwrap().node_in.unwrap());
    let mut timeline = Timeline::new(view());
    press_at(&mut timeline, &clips, x, y);
    let low = content.bottom() - content.height * 0.2;
    assert_eq!(drag_to(&mut timeline, &clips, x, low).len(), 1);
    for _ in 0..3 {
        assert!(drag_to(&mut timeline, &clips, x, low).is_empty());
    }
}

#[test]
fn taking_a_fade_handle_does_not_pick_the_clip_up() {
    // A fade drag moves the fade and nothing else: the clip stays put and
    // is not even opened, the way grabbing a resize grip does not open it.
    let clip = a_clip(ClipKind::Audio, 0.0, 0.0);
    let clips = vec![clip.clone()];
    let block = block_of(&clip);
    let (x, y) = centre(fade_anatomy(block, &clip).unwrap().handle_in);
    let mut timeline = Timeline::new(view());
    press_at(&mut timeline, &clips, x, y);
    let edits = drag_to(&mut timeline, &clips, x + 40.0, y + 30.0);
    assert!(
        edits
            .iter()
            .all(|e| matches!(e, ArrangeEdit::SetFade { .. })),
        "asked for {edits:?}"
    );
    assert_eq!(
        timeline.selection(),
        &[clip.id],
        "the clip is chosen, though"
    );
}

// ------------------------------------------- the curve against the file ---

/// The clip above, sized so its file exactly fills one bar of it — the shape
/// a drop makes, before anybody has dragged the block anywhere.
fn a_one_bar_take(fade_in: f32, fade_out: f32) -> ClipInfo {
    let mut clip = a_clip(ClipKind::Audio, fade_in, fade_out);
    clip.length = BAR;
    clip.audio.natural_length = BAR;
    clip
}

#[test]
fn dragging_a_loop_out_leaves_the_fades_the_length_they_were() {
    // Reported from using the window: *"extending a loop on a clip is
    // affecting the fade lengths on the clip please make it so it doesnt do
    // that."*
    //
    // A fade is frames of the **file** — that is what the handles are placed
    // against (`content_span`), what the host stores, and what the editor
    // reads out in milliseconds. The curve was measured against the *block*
    // instead, so dragging a one-bar loop out to four bars drew a fade four
    // times as long over a clip whose fade had not moved, and the curve and
    // its own handle stopped agreeing.
    let clip = a_one_bar_take(0.5, 0.25);
    let before = fade_curve(block_of(&clip), &clip, FadeEnd::In);

    let mut looped = clip.clone();
    looped.length = BAR * 4;
    looped.loop_length = Some(BAR);
    let after = fade_curve(block_of(&looped), &looped, FadeEnd::In);

    let (from, to) = (
        before.last().unwrap().0 - before[0].0,
        after.last().unwrap().0 - after[0].0,
    );
    assert!(
        (from - to).abs() < 0.5,
        "the fade was {from} points wide and the loop made it {to}"
    );
}

#[test]
fn the_curve_ends_where_its_own_handle_sits() {
    // One fact, two drawings: the handle marks where the fade ends and the
    // curve reaches full there. On a block longer than its file they used to
    // disagree, which is the visible half of the bug above.
    let mut clip = a_one_bar_take(0.5, 0.25);
    clip.length = BAR * 3;
    let block = block_of(&clip);
    let anatomy = fade_anatomy(block, &clip).unwrap();

    let end_in = fade_curve(block, &clip, FadeEnd::In).last().unwrap().0;
    assert!(
        (end_in - (anatomy.handle_in.x + anatomy.handle_in.width / 2.0)).abs() < 1.0,
        "the fade-in curve ends at {end_in} and its handle is at {:?}",
        anatomy.handle_in
    );

    let start_out = fade_curve(block, &clip, FadeEnd::Out)[0].0;
    assert!(
        (start_out - (anatomy.handle_out.x + anatomy.handle_out.width / 2.0)).abs() < 1.0,
        "the fade-out curve starts at {start_out} and its handle is at {:?}",
        anatomy.handle_out
    );
}

// ------------------------------------------------------------- polish ---
//
// > *"the clip fades also feels a little janky please make it have really
// > polished ux like fl studios clip fades"*
//
// Four things made it feel that way, and each is a test below: the handle
// jumped under the pointer on the first move of a drag because the drag was
// absolute; so did the node; nothing said which gesture was in hand, so the
// cursor could not say either; and there was no way back to *no fade* short
// of dragging the handle into the corner by eye.

/// **The handle moves with the pointer, not to it.** Pressed four pixels
/// right of the fade's end and dragged a quarter of the block, the fade end
/// is a quarter of the block from where it was — not a quarter plus four.
#[test]
fn a_handle_pressed_off_centre_moves_by_the_distance_dragged() {
    let clip = a_clip(ClipKind::Audio, 0.25, 0.0);
    let clips = vec![clip.clone()];
    let block = block_of(&clip);
    let anatomy = fade_anatomy(block, &clip).unwrap();
    let (x, y) = centre(anatomy.handle_in);
    let grabbed = x + 4.0;
    let mut timeline = Timeline::new(view());
    press_at(&mut timeline, &clips, grabbed, y);
    let edits = drag_to(&mut timeline, &clips, grabbed + block.width * 0.25, y);
    let ArrangeEdit::SetFade { fraction, .. } = edits[0] else {
        panic!("asked for {edits:?}");
    };
    assert!(
        (fraction - 0.5).abs() < 0.005,
        "a quarter more than a quarter is a half, not {fraction}"
    );
}

/// The same for the out handle, measured from the end.
#[test]
fn the_out_handle_pressed_off_centre_moves_by_the_distance_dragged() {
    let clip = a_clip(ClipKind::Audio, 0.0, 0.25);
    let clips = vec![clip.clone()];
    let block = block_of(&clip);
    let anatomy = fade_anatomy(block, &clip).unwrap();
    let (x, y) = centre(anatomy.handle_out);
    let grabbed = x - 3.0;
    let mut timeline = Timeline::new(view());
    press_at(&mut timeline, &clips, grabbed, y);
    let edits = drag_to(&mut timeline, &clips, grabbed - block.width * 0.25, y);
    let ArrangeEdit::SetFade { end, fraction, .. } = edits[0] else {
        panic!("asked for {edits:?}");
    };
    assert_eq!(end, FadeEnd::Out);
    assert!((fraction - 0.5).abs() < 0.005, "fraction {fraction}");
}

/// **And the node.** Pressed three pixels under its centre and not moved, it
/// asks for nothing; moved up by a fifth of the band, the curve's midpoint
/// is a fifth higher than it was — the node stays under the finger.
#[test]
fn a_node_pressed_off_centre_bends_by_the_distance_dragged() {
    let clip = a_clip(ClipKind::Audio, 0.5, 0.0);
    let clips = vec![clip.clone()];
    let block = block_of(&clip);
    let (_, content) = clip_bands(block);
    let node = fade_anatomy(block, &clip).unwrap().node_in.unwrap();
    let (x, y) = centre(node);
    let mut timeline = Timeline::new(view());
    press_at(&mut timeline, &clips, x, y + 3.0);
    assert!(
        drag_to(&mut timeline, &clips, x, y + 3.0).is_empty(),
        "a press that has not moved bent the curve"
    );
    let edits = drag_to(&mut timeline, &clips, x, y + 3.0 - content.height * 0.2);
    let ArrangeEdit::SetFadeTension { tension, .. } = edits[0] else {
        panic!("asked for {edits:?}");
    };
    // A straight fade's midpoint is at half; a fifth higher is 0.7 of the
    // band, and the tension that puts it there is whatever `bend` says.
    let wanted = fontelle_types::tension_for_midpoint(0.7);
    assert!(
        (tension - wanted).abs() < 0.02,
        "tension {tension} against {wanted} for a midpoint at 0.7"
    );
}

/// The canvas says which fade gesture is in hand, so the window can keep
/// the cursor it showed on hover for the whole drag rather than switching
/// to the body's hand the moment the pointer leaves the handle.
#[test]
fn the_timeline_says_when_a_fade_or_its_bend_is_in_hand() {
    use fontelle_ui::canvas::FadeGrip;
    let clip = a_clip(ClipKind::Audio, 0.5, 0.0);
    let clips = vec![clip.clone()];
    let block = block_of(&clip);
    let anatomy = fade_anatomy(block, &clip).unwrap();
    let mut timeline = Timeline::new(view());
    assert_eq!(timeline.fade_grip(), None);

    let (x, y) = centre(anatomy.handle_in);
    press_at(&mut timeline, &clips, x, y);
    assert_eq!(timeline.fade_grip(), Some(FadeGrip::Handle));
    timeline.release();
    assert_eq!(timeline.fade_grip(), None);

    let (x, y) = centre(anatomy.node_in.unwrap());
    press_at(&mut timeline, &clips, x, y);
    assert_eq!(timeline.fade_grip(), Some(FadeGrip::Node));
    timeline.release();

    let (x, y) = centre(block);
    press_at(&mut timeline, &clips, x, y);
    assert_eq!(timeline.fade_grip(), None, "a body drag is not a fade");
}

/// **Double-click takes it back.** On a handle, the fade is gone; on a node,
/// the bend is straight again. The one way to *no fade* used to be dragging
/// the handle into the corner and hoping it reached zero.
#[test]
fn a_double_click_on_a_handle_removes_the_fade_and_on_a_node_straightens_it() {
    let mut clip = a_clip(ClipKind::Audio, 0.5, 0.3);
    clip.audio.fade_in_tension = 0.6;
    let clips = vec![clip.clone()];
    let block = block_of(&clip);
    let anatomy = fade_anatomy(block, &clip).unwrap();
    let mut timeline = Timeline::new(view());

    let (x, y) = centre(anatomy.handle_in);
    let edits = timeline.double_press(MouseButton::Left, x, y, &layout(), &clips);
    assert_eq!(
        edits,
        vec![ArrangeEdit::SetFade {
            clip: clip.id,
            end: FadeEnd::In,
            fraction: 0.0
        }]
    );

    let (x, y) = centre(anatomy.handle_out);
    let edits = timeline.double_press(MouseButton::Left, x, y, &layout(), &clips);
    assert_eq!(
        edits,
        vec![ArrangeEdit::SetFade {
            clip: clip.id,
            end: FadeEnd::Out,
            fraction: 0.0
        }]
    );

    let (x, y) = centre(anatomy.node_in.unwrap());
    let edits = timeline.double_press(MouseButton::Left, x, y, &layout(), &clips);
    assert_eq!(
        edits,
        vec![ArrangeEdit::SetFadeTension {
            clip: clip.id,
            end: FadeEnd::In,
            tension: 0.0
        }]
    );

    // And nothing is picked up by it: the double-click is not the start of a
    // drag.
    assert_eq!(timeline.fade_grip(), None);
}

/// The length a fade drag is showing, in words: seconds of the file, from
/// the fraction the block carries and how long the file is.
#[test]
fn a_fade_reads_in_seconds_of_the_file() {
    use fontelle_ui::canvas::fade_caption;
    let mut clip = a_clip(ClipKind::Audio, 0.25, 0.0);
    clip.audio.seconds = 8.0;
    assert_eq!(fade_caption(&clip, FadeEnd::In), "fade in 2.00 s");
    clip.audio.fade_out = 0.05;
    assert_eq!(fade_caption(&clip, FadeEnd::Out), "fade out 0.40 s");
    // A short one reads in milliseconds, as a fade this short is spoken of.
    clip.audio.fade_out = 0.01;
    assert_eq!(fade_caption(&clip, FadeEnd::Out), "fade out 80 ms");
}

// --------------------------------------------- several clips at once (#57) ---

/// `n` clips of `kind` with ids of their own — `a_clip` makes every one
/// from a fresh arena, so they would all share one.
fn distinct(kinds: &[ClipKind]) -> Vec<ClipInfo> {
    let mut arena: Arena<ClipId, ()> = Arena::default();
    kinds
        .iter()
        .enumerate()
        .map(|(lane, kind)| {
            let mut clip = a_clip(*kind, 0.0, 0.0);
            clip.id = arena.insert(());
            clip.lane = lane;
            clip
        })
        .collect()
}

/// Board report #57 (Ty, 2026-12-03): *"when having multiple audio clips
/// selected and then you edit a clip fade, that clip fade applies to every
/// highlighted clip"*. The same fade **in time** on each — a shorter clip
/// takes a bigger share of itself.
#[test]
fn a_fade_dragged_on_one_of_several_selected_clips_fades_them_all_alike() {
    let made = distinct(&[ClipKind::Audio, ClipKind::Audio, ClipKind::Notes]);
    let (a, mut b, notes) = (made[0].clone(), made[1].clone(), made[2].clone());
    b.length = BAR;
    let clips = vec![a.clone(), b.clone(), notes.clone()];
    let mut timeline = Timeline::new(view());
    timeline.select(vec![a.id, b.id, notes.id]);
    let block = block_of(&a);
    let (x, y) = centre(fade_anatomy(block, &a).unwrap().handle_in);
    press_at(&mut timeline, &clips, x, y);
    assert_eq!(
        timeline.selection().len(),
        3,
        "the press kept the selection"
    );
    let edits = drag_to(&mut timeline, &clips, block.x + block.width * 0.25, y);
    let [ArrangeEdit::SetFades { end, fades }] = &edits[..] else {
        panic!("asked for {edits:?}");
    };
    assert_eq!(*end, FadeEnd::In);
    assert_eq!(
        fades.len(),
        2,
        "both audio clips, not the note clip: {fades:?}"
    );
    let of = |id| fades.iter().find(|(c, _)| *c == id).unwrap().1;
    assert!((of(a.id) - 0.25).abs() < 0.01, "{fades:?}");
    assert!(
        (of(b.id) - 0.5).abs() < 0.01,
        "half as long, twice the share: {fades:?}"
    );
}

#[test]
fn a_fade_on_a_clip_outside_the_selection_is_that_clips_alone() {
    let made = distinct(&[ClipKind::Audio, ClipKind::Audio]);
    let (a, b) = (made[0].clone(), made[1].clone());
    let clips = vec![a.clone(), b.clone()];
    let mut timeline = Timeline::new(view());
    timeline.select(vec![b.id]);
    let block = block_of(&a);
    let (x, y) = centre(fade_anatomy(block, &a).unwrap().handle_in);
    press_at(&mut timeline, &clips, x, y);
    let edits = drag_to(&mut timeline, &clips, block.x + block.width * 0.25, y);
    assert!(
        matches!(edits[..], [ArrangeEdit::SetFade { clip, .. }] if clip == a.id),
        "{edits:?}"
    );
}
