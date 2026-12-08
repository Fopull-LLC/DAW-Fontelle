# The arranging-feel round (0.37.0)

From a user's report (2026-12-07), sorted by Ty: some of it goes into the
studio for everyone, one item becomes a preference, and the update learns to
point people at preferences that are new to them. Beta first, then stable
once it has been tested.

## Into the studio for everyone

1. **Grid-relative paste.** A copied phrase remembers how far its first note
   sits from the nearest line of the grid in use when it was copied
   (`NoteClipboard::lead`, signed). A paste snaps the place to the grid as it
   does now and then adds that lead back, so a phrase that starts 10 ticks
   late after beat 1 lands 10 ticks late after the beat it is pasted on. A
   phrase copied on the grid has a lead of 0 and pastes exactly as before.
   Snap off means no grid, so the lead is 0.
2. **Grid-relative dragging.** A note drag snaps *how far the note moves*,
   not where it lands. The grabbed note's distance from its nearest line is
   kept across any number of lines. The **pull-in**: when the unsnapped
   position comes within a small reach of a line, the note lands on the line
   instead. The reach is 6 px, capped at half the note's offset, so a plain
   drag never crosses into it. A note already on the grid moves exactly as
   before. Resizing is unchanged.
3. **Focus without editing.** The first press that brings the window back
   from another program is swallowed if it lands on something that edits:
   the roll's grid or lane, or the arrangement's tracks. A press on a button,
   menu or the transport still works. It is caught in both event orders the
   platforms use. If the press arrives while the window is not focused
   (Wayland can send the button before the keyboard enter), it is swallowed.
   If it arrives within 300 ms of `Focused(true)` with no press in between
   (X11, Windows, macOS), it is swallowed too.
4. **Follow the playhead.** A toggle on the roll's toolbar, with a shortcut
   (an `Action`, so it can be rebound). It is kept in the settings and also
   listed as a row under Editing. While the transport plays and the playhead
   is in the open clip, the roll pages so the playhead stays on screen. It
   holds still while a gesture is under way, so editing a spot during
   playback is not dragged away from.
5. **Velocity without flattening.** Shift held while dragging a bar of a
   selection moves every selected note by the same amount from where it was
   at the press, as the keyboard nudge does. Each note is clamped to the
   range on its own.
6. **Readable levels.**
   - A dB scale beside each mixer meter, and marks beside each fader at the
     fader's own taper.
   - Meter bars drawn in zones: green, then amber from −12 dBFS, then red
     from −3 dBFS. These are the transport meter's existing boundaries, now
     shared.
   - The transport bar's peak-hold line takes the colour of the zone it is
     holding, so red means the red zone and nothing else.
   - Amber is derived from the theme's two meter colours, so no theme needs
     a new colour.
   - To make room for the numbers, a strip is 84 px wide by default (was
     76) and its meter 18 px (was 22).

## As a preference

7. **Click empty space to deselect.** On, a press on empty grid with notes
   selected only clears the selection, even with the Draw or Paint tool; the
   next press draws. Off is today's behaviour, and the default.

## New preferences after an update

8. Every settings row can say which version it first appeared in
   (`SettingRow::since`). On the first launch after an update, the rows newer
   than the version that ran before are counted. When the studio opens, a
   prompt asks: *"This update added N new preferences. Set them up now?"* Yes
   opens Settings on the first one's section, scrolled to it, with every new
   row marked until the page closes. *Not now* dismisses it. It asks once per
   update.

## Open question for Ty

9. **"Open the clicked clip at the playhead."** Opening a clip already opens
   its roll and draws the playhead in it. What does not happen is scrolling:
   the roll keeps whatever scroll it had, so in a long clip the playhead can
   be off screen when the clip opens. That is most likely what the report
   means by *"show that part of the clip so I don't have to scroll to find
   it"*. Built as: when a clip opens from the arrangement and the playhead
   is inside it but off screen, the roll scrolls to put it a quarter of the
   way in. If the report meant something else, this is cheap to take out.
