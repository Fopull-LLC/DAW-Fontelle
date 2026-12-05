//! The ramp a seek during playback is faded with (board report #62: *"weird
//! piercing screeching sound when dragging time bar in large projects"*).
//! A jump that cut every voice mid-wave was a click; a drag of them, a
//! screech. Faded, the old place goes quiet before the new one comes up.

#[test]
fn a_fade_out_ends_in_silence_and_a_fade_in_starts_from_it() {
    let channels = 2;
    let frames = 64;
    let mut out = vec![1.0f32; frames * channels];
    fontelle_engine::declick(&mut out, channels, false);
    assert!((out[0] - 1.0).abs() < 0.05, "starts where it was");
    assert!(out[(frames - 1) * channels].abs() < 1e-6, "ends silent");
    assert!(
        out[(frames - 1) * channels + 1].abs() < 1e-6,
        "on every channel"
    );
    for pair in out.chunks(channels).collect::<Vec<_>>().windows(2) {
        assert!(pair[1][0] <= pair[0][0], "falls and never rises");
    }

    let mut back = vec![1.0f32; frames * channels];
    fontelle_engine::declick(&mut back, channels, true);
    assert!(back[0].abs() < 1e-6, "starts silent");
    assert!(
        (back[(frames - 1) * channels] - 1.0).abs() < 0.05,
        "comes all the way up"
    );
}
