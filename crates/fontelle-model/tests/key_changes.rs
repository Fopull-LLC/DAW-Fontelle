//! Key changes (board report #59, Ty, 2026-12-03: *"no way to do key
//! changes currently, we should make a marker system for key changes similar
//! to the time signature changing markers"*).
//!
//! Kept the way signature changes are: one a bar, in bar order, beside the
//! song's own key (which is what holds before the first change); set, moved
//! and taken away as one undo each; and a song without any saves exactly as
//! it did. A change may also say *no key from here* — a free section in a
//! song that is otherwise in one.

use fontelle_model::{Command, History, MoveKeyChange, Project, SetKey, SetKeyChange};
use fontelle_types::{KeyChange, KeyScale, PPQN};

fn d_minor() -> KeyScale {
    KeyScale::new(2, "minor")
}

fn c_major() -> KeyScale {
    KeyScale::new(0, "major")
}

#[test]
fn a_song_without_changes_writes_none() {
    let song = Project::new("song");
    let written = serde_json::to_string(&song).unwrap();
    assert!(!written.contains("key_changes"), "{written}");
    assert_eq!(song.key_at_bar(12), None);
}

#[test]
fn the_song_key_holds_until_the_first_change_and_each_change_until_the_next() {
    let mut song = Project::new("song");
    SetKey::new(Some(c_major())).apply(&mut song).unwrap();
    SetKeyChange::put(4, Some(d_minor()))
        .apply(&mut song)
        .unwrap();
    SetKeyChange::put(8, None).apply(&mut song).unwrap();
    assert_eq!(song.key_at_bar(0), Some(c_major()));
    assert_eq!(song.key_at_bar(3), Some(c_major()));
    assert_eq!(song.key_at_bar(4), Some(d_minor()));
    assert_eq!(song.key_at_bar(7), Some(d_minor()));
    assert_eq!(song.key_at_bar(8), None, "no key from bar 9");
    assert_eq!(song.key_at_bar(40), None);
    // By tick, through the song's own bars.
    assert_eq!(song.key_at(4 * 4 * PPQN - 1), Some(c_major()));
    assert_eq!(song.key_at(4 * 4 * PPQN), Some(d_minor()));
}

#[test]
fn a_change_is_set_replaced_and_taken_away_each_as_one_undo() {
    let mut song = Project::new("song");
    let mut history = History::new();
    history
        .apply(Box::new(SetKeyChange::put(4, Some(d_minor()))), &mut song)
        .unwrap();
    assert_eq!(song.key_changes, vec![KeyChange::new(4, Some(d_minor()))]);
    history
        .apply(Box::new(SetKeyChange::put(4, Some(c_major()))), &mut song)
        .unwrap();
    assert_eq!(song.key_changes.len(), 1, "replaced, not doubled");
    assert_eq!(song.key_at_bar(4), Some(c_major()));
    history
        .apply(Box::new(SetKeyChange::remove(4)), &mut song)
        .unwrap();
    assert!(song.key_changes.is_empty());

    history.undo(&mut song).unwrap().unwrap();
    assert_eq!(song.key_at_bar(4), Some(c_major()));
    history.undo(&mut song).unwrap().unwrap();
    assert_eq!(song.key_at_bar(4), Some(d_minor()));
    history.undo(&mut song).unwrap().unwrap();
    assert!(song.key_changes.is_empty());
}

#[test]
fn changes_are_kept_in_bar_order() {
    let mut song = Project::new("song");
    for bar in [9, 2, 5] {
        SetKeyChange::put(bar, Some(d_minor()))
            .apply(&mut song)
            .unwrap();
    }
    let bars: Vec<u32> = song.key_changes.iter().map(|c| c.bar).collect();
    assert_eq!(bars, vec![2, 5, 9]);
}

#[test]
fn bar_one_is_the_song_key_and_cannot_be_taken_away() {
    let mut song = Project::new("song");
    SetKeyChange::put(0, Some(d_minor()))
        .apply(&mut song)
        .unwrap();
    assert_eq!(
        song.key,
        Some(d_minor()),
        "bar 1's change is the song's key"
    );
    assert!(song.key_changes.is_empty());
    assert!(SetKeyChange::remove(0).apply(&mut song).is_err());
}

#[test]
fn a_change_moves_to_another_bar_and_one_undo_puts_back_what_it_covered() {
    let mut song = Project::new("song");
    let mut history = History::new();
    history
        .apply(Box::new(SetKeyChange::put(4, Some(d_minor()))), &mut song)
        .unwrap();
    history
        .apply(Box::new(SetKeyChange::put(6, Some(c_major()))), &mut song)
        .unwrap();
    history
        .apply(Box::new(MoveKeyChange::new(4, 6)), &mut song)
        .unwrap();
    assert_eq!(song.key_changes, vec![KeyChange::new(6, Some(d_minor()))]);
    history.undo(&mut song).unwrap().unwrap();
    assert_eq!(
        song.key_changes,
        vec![
            KeyChange::new(4, Some(d_minor())),
            KeyChange::new(6, Some(c_major()))
        ]
    );
    assert!(MoveKeyChange::new(4, 0).apply(&mut song).is_err());
    assert!(
        MoveKeyChange::new(5, 7).apply(&mut song).is_err(),
        "none at bar 6"
    );
}

#[test]
fn changes_survive_a_save_and_cross_the_wire() {
    let mut song = Project::new("song");
    let mut put = SetKeyChange::put(4, Some(d_minor()));
    put.apply(&mut song).unwrap();
    SetKeyChange::put(8, None).apply(&mut song).unwrap();
    let back: Project = serde_json::from_str(&serde_json::to_string(&song).unwrap()).unwrap();
    assert_eq!(back.key_changes, song.key_changes);

    // The applied edit, as a collaborator receives it, undoes on their side.
    let wire = serde_json::to_string(&put.to_edit()).unwrap();
    let edit: fontelle_model::wire::Edit = serde_json::from_str(&wire).unwrap();
    let mut theirs = back.clone();
    edit.into_command().invert().apply(&mut theirs).unwrap();
    assert_eq!(theirs.key_at_bar(4), None);
}
