mod analyze;
mod analyze_pages;
mod audio_clip;
mod automation;
mod autoscroll;
mod browser;
mod carry;
mod chord_strip;
mod disgusting_beat;
mod effect;
mod favorites;
mod flopsynth;
mod glide;
mod guide;
mod instrument;
mod keybinds;
mod keymap;
mod lyrics;
mod master_meter;
mod menu;
mod meter_view;
mod mixer;
mod note_clipboard;
mod notepad;
mod overlays;
mod particles;
mod piano_roll;
mod plugin_menu;
mod preedit;
mod prefabs;
mod presence;
mod preset_bar;
mod rack;
mod roll_scale;
mod scrollbar;
mod settings_page;
mod share;
mod singer_panel;
mod singer_picker;
mod soundfont_suite;
mod spring;
mod text_entry;
mod theme_editor;
mod timeline;
mod tools;
mod tune;
mod vocal_edit;
mod vocal_pitch;
mod voicebank_page;
mod welcome;

pub use audio_clip::{ANALYZE_CLIP, audio_analyze_button};
pub use audio_clip::{
    AUDIO_ROWS, AudioControl, AudioEditorLayout, AudioField, FilterBlockParts, MASTER_ROUTE,
    MAX_CLIP_PITCH, MIN_CLIP_PITCH, audio_editor_content_height, audio_editor_hit,
    audio_editor_layout, audio_knob_rect, audio_row_block, audio_row_caption, audio_row_choices,
    audio_row_chosen, audio_row_control, audio_row_control_rect, audio_row_filter_param,
    audio_row_fraction, audio_row_is_on, audio_row_label, audio_row_neutral, audio_row_tip,
    audio_row_value, audio_row_value_at, audio_rows, audio_slider_at, audio_slider_x_of,
    choose_audio_route, choose_audio_row, copy_audio_field, filter_block_parts, nudge_audio_row,
    nudge_route, set_audio_row_fraction, set_audio_row_from_text, toggle_audio_row,
};
pub use automation::{
    AutomationBlock, CURVE_SHAPES, PointMenuRow, automation_block, automation_polyline,
    block_tick_at, block_value_at, block_x_of_tick, block_y_of_value, curve_label, next_curve,
    point_menu,
};
pub use autoscroll::{AUTOSCROLL_DEAD_ZONE, AUTOSCROLL_TAP_S, Autoscroll};
pub use browser::{
    BrowserHit, BrowserLayout, BrowserList, BrowserMode, SettingControl, SettingPress,
    TAB_WORD_MIN_WIDTH, browser_file_share_at, browser_focus_step, browser_hit, browser_layout,
    browser_layout_for, browser_layout_split, browser_layout_split_at, browser_row_carries,
    kind_icon, row_under, scrolled, setting_control_rect, setting_press, setting_slider_at,
    setting_slider_groove, setting_slider_x_of, tab_shows_word,
};
pub use carry::{
    CARRY_PAD, Carried, CarryOscillator, CarryRack, CarryRelease, CarryScene, CarryTarget,
    CarryTimeline, carry_chip, carry_chip_lifted, carry_note, carry_release, carry_target,
    held_note,
};
pub use chord_strip::{
    ChordStripHit, ChordStripLayout, TYPE_CHORD, chord_chip_caption, chord_strip_hit,
    chord_strip_layout, chord_strip_layout_with_room, chord_strip_words, next_extension,
    next_inversion, next_voicing, suggest_label,
};
pub use effect::{
    EQ_MAX_DB, EQ_MAX_HZ, EQ_MIN_HZ, EqField, EqHandle, EqHit, EqLayout, InsertInfo, NO_KEY,
    SPECTRUM_BANDS, SPECTRUM_BOTTOM_DB, SPECTRUM_TOP_DB, band_home_hz, display_of, effect_params,
    effect_view, eq_band_curve_points, eq_curve_points, eq_field_caption, eq_freq_at, eq_gain_at,
    eq_hit, eq_layout, eq_layout_for, eq_nudge_freq, eq_nudge_gain, eq_nudge_mix, eq_nudge_q,
    eq_right_click, eq_x_of_freq, eq_y_of_gain, format_hz, next_band_channel, next_band_type,
    spectrum_band_hz, spectrum_points,
};
pub(crate) use favorites::plugin_label;
pub use favorites::{
    EffectRow, FAVORITES_HEADING, InstrumentRow, PickerRow, RESCAN_PLUGINS, effect_menu_rows,
    instrument_menu_rows, narrowed_rows, plugin_picker_rows, singer_instrument_menu_rows,
};
pub use scrollbar::RowScrollbar;
pub mod gestures;
pub use flopsynth::{
    ADD_EFFECT, ADD_ROUTE, BADGE_H, BADGE_W, BadgeAnatomy, CANOPY_HEIGHT, CAPTION_ROOM, CARD_GAP,
    CARD_HEADER, CARD_PAD, CELL_FLOOR, CELL_TEXT_H, CHIP_CHEVRON, CHIP_INSET, CHIP_TEXT_INDENT,
    CHIP_TEXT_ROOM, CardLayout, CellAnatomy, EnvCorners, EnvNode, EnvelopePicture, FLOP_CELL_H,
    FLOP_CELL_HALF, FLOP_CELL_W, FLOP_GRID, FROM_WAVE, FX_RACK_ROW, FX_RACK_W, FlopsynthCard,
    FlopsynthHit, FlopsynthLayout, FlopsynthPage, FlopsynthPicture, FlopsynthRoute,
    FlopsynthShowing, FlopsynthView, FxRackHit, FxRackRow, FxRackSlot, Grid, HeaderChip,
    INSPECTOR_ROW, KNOB_LARGE, KNOB_MEDIUM, KNOB_SMALL, KnobSize, LfoShapeHit, MATRIX_HEADS,
    MATRIX_ROW, MATRIX_ROWS_LEAST, MatrixHeader, MatrixHit, MatrixRow, Measure, NAMEPLATE_CHIP_W,
    NO_VIA, NODE_GRAB, PICTURE_FLOOR, PICTURE_HEIGHT, PRESET_ROW, PresetBrowse, PresetShelf,
    PresetThumbnail, PresetsHit, PresetsLayout, RESPONSE_BOTTOM_DB, RESPONSE_TOP_DB, RING_BAND,
    RING_GAP, SCALE_CHIP_W, SCALES, STRIP_HEIGHT, TAB_HEIGHT, TUNE_GRID, badge_anatomy, badge_at,
    badge_caption, badge_points, canopy_eyes, cell_anatomy, cell_span, cell_span_measured,
    control_at, env_corners, env_curve_points, env_loop_span, env_node_at, env_node_drag,
    env_node_position, estimated_width, filter_xy_at, flop_knob_rect, flopsynth_hit,
    flopsynth_layout, flopsynth_layout_with, flopsynth_tab_at, fx_rack_hit, fx_rack_landing,
    fx_rack_mix_at, is_nameplate_control, lamp_dots, lfo_curve_points, lfo_point_add,
    lfo_point_drag, lfo_shape_curve_points, lfo_shape_hit, lfo_shape_point_at, lfo_tension_drag,
    matrix_depth_at, matrix_hit, picture_control, preset_about, preset_about_for, preset_about_row,
    preset_matches, preset_page_rows, preset_shelves, preset_step, presets_hit, presets_scroll_to,
    presets_shelf_max_scroll, response_curve_points, ring_band, ring_bands, ring_depth, ring_dot,
    ring_hit, ring_hit_index, ring_live, ring_range, route_landing, sound_outline_points,
    spectrum_bars, step_at, step_bars, wave_curve_points, wave_position_at, wrap_words,
};
pub use flopsynth::{
    MORE_CHIP, PACK_ACTIONS, WAVE_ACTIONS, bar_at, draw_point, harmonic_bars, wave_edit_action,
    wave_edit_address, wave_tool_address, wave_tool_layer,
};
pub use gestures::{
    BADGE_CLICK_SLOP, BadgeGesture, FlopKnobMenu, FlopKnobMenuItem, NUDGE, NUDGE_FINE, Precision,
    Typed, badge_gesture, flop_knob_menu, flopsynth_tip, hover_bubble_rect, inspector_after_click,
    knob_drag, lfo_draw_switch, matrix_tip, nudged, parse_typed, wheel_nudge,
};
pub use guide::{
    GUIDE, GuideChoice, GuideKind, GuideMedia, GuidePage, GuideSection, GuideTarget, HELP_CLOSE,
    HELP_LINKS, HELP_SHORTCUTS, HELP_TITLE, HelpBlock, HelpHit, HelpLayout, HelpLink, TOUR_BACK,
    TOUR_CARD_WIDTH, TOUR_DONE, TOUR_MEDIA_WIDTH, TOUR_NEXT, TourHit, TourLayout, help_hit,
    help_layout, help_scroll_max, help_scrolled, help_text_width, tour_hit, tour_layout,
    tour_steps, tour_text_width,
};
pub use instrument::{
    CELL_HEIGHT, CELL_WIDTH, CHIP_HEIGHT, CHIP_WIDTH, InstrumentGroup, InstrumentLayout,
    InstrumentParam, InstrumentView, MIXER_GAIN, MIXER_PAN, ParamKind, choice_index,
    instrument_hit, instrument_key_hit, instrument_layout, knob_value, next_value,
};
pub use keybinds::{
    KEYBIND_SECTIONS, KEYBINDS_CLOSE, KEYBINDS_HINT, KEYBINDS_LISTENING, KEYBINDS_PRESS,
    KEYBINDS_RESET, KEYBINDS_TITLE, KeybindEntry, KeybindRow, KeybindSection, KeybindsHit,
    KeybindsLayout, keybinds_hit, keybinds_layout, keybinds_scroll_max, keybinds_scrolled,
};
pub use keymap::{Action, Chord, ChordKey, Context, Keymap, Rebind};
pub use menu::{
    CHOSEN_MARK, ContextMenu, MENU_TEXT_INSET, MenuEntry, NAME_CARET, STAR_WIDTH, THUMB_H, THUMB_W,
    automate_menu, context_menu_hit, context_menu_layout, context_menu_layout_beside,
    context_menu_star_hit, export_menu_choice, export_menu_entries, input_menu_choice,
    input_menu_entries, instrument_menu_entries, keep_starred_row_in_place, menu_matches,
    name_prompt_entries, thumbnail_points,
};
pub use menu::{
    KnobMenuRow, RENDER_EACH_ROW, RENDER_MIXED_ROWS, RENDER_SELECTED_ROWS, VocalTrackChoice,
    knob_menu, vocal_track_menu_choice, vocal_track_menu_entries,
};
pub use overlays::{
    ConfirmLayout, JobCardLayout, SAVE_PROMPT_DISCARD, SAVE_PROMPT_SAVE, SAVED_FLASH_SECONDS,
    SAVED_FLASH_TEXT, SavePromptLayout, SavedFlash, TOAST_SECONDS, ToastLayout, confirm_layout,
    job_card_layout, project_caption, save_prompt_layout, saved_flash, toast_layout,
};
pub use particles::{Fleck, FleckKind, MAX_BURSTS, PARTICLE_SECONDS, Particles};
pub use plugin_menu::{
    NEXT_PRESET, PREVIOUS_PRESET, PluginMenuInput, PluginMenuKey, PluginMenuOutcome, PluginMenuRow,
    PluginPresetMenu, SHOW_IN_BROWSER, plugin_preset_menu,
};
pub use presence::{
    Marks, Places, PlayheadGlide, SAID_SECONDS, Spot, Toward, arrangement_playhead_x,
    arrangement_pointer, arrangement_spot, follow_roll, follow_timeline, glide_spot, person_marks,
    roll_pointer, roll_spot, said_bubble, seen_roll, seen_timeline,
};
pub use preset_bar::{
    NO_PRESET, PLUGIN_HEADER_HEIGHT, PLUGIN_PRESETS_HEADING, PRESET_MENU_HEADING, PluginHeaderView,
    PresetBarHit, PresetBarLayout, PresetBarView, PresetChoice, PresetDevice, PresetMenuRow,
    RANDOM_PRESET, USER_MARK, plugin_header_hit, plugin_header_layout, preset_bar_hit,
    preset_bar_layout, preset_bar_name, preset_menu, preset_menu_marking, preset_menu_star,
    random_preset_row,
};
pub use settings_page::{
    SETTINGS_CLOSE, SETTINGS_EMPTY, SETTINGS_TITLE, SettingBadge, SettingsPageHit,
    SettingsPageLayout, SettingsPageRow, SettingsSection, settings_page_hit, settings_page_layout,
    settings_page_row_height, settings_page_row_top, settings_page_scroll_max,
    settings_page_scrolled, settings_sections,
};
/// Where a zoom should land, given the grid it is zooming and where the
/// pointer is.
///
/// > *"i dont like when i zoom in and out its based around where my playhead
/// > is and i dont like that i want it to be based on my cursor for maximum
/// > user control."*
///
/// **The pointer when it is over the grid, and the middle otherwise.** The
/// wheel already worked this way; the toolbar buttons and the `+`/`-` keys
/// took the middle unconditionally, which on a view scrolled to follow the
/// playhead is the playhead near enough — which is exactly what that reads as.
///
/// The fallback is not a compromise: a button pressed with the pointer down on
/// the toolbar has no meaningful anchor of its own, and the middle of what you
/// are looking at is the one answer that does not throw the view somewhere you
/// were not.
///
/// One function rather than the rule written at each of the three call sites,
/// because three copies is somewhere for them to disagree — which is how two
/// of them came to be wrong while the third was right.
pub fn zoom_anchor(grid: crate::layout::Rect, cursor: (f32, f32)) -> f32 {
    let (x, y) = cursor;
    if grid.contains(x, y) {
        x
    } else {
        grid.x + grid.width / 2.0
    }
}

pub use analyze::{
    ANALYZE_DESIGN, ANALYZE_DESIGN_MINIMUM, AnalyzeAction, AnalyzeCard, AnalyzeCardLayout,
    AnalyzeClarity, AnalyzeEdit, AnalyzeEditChange, AnalyzeEditOp, AnalyzeHit, AnalyzeImage,
    AnalyzeKey, AnalyzeLane, AnalyzeLayout, AnalyzeMode, AnalyzeNotePart, AnalyzePage,
    AnalyzeScaleRow, AnalyzeState, AnalyzeText, AnalyzeTool, AnalyzeView, AnalyzedChord,
    AnalyzedNote, analyze_cents_tag, analyze_hit, analyze_layout, analyze_pitch, analyze_press,
    analyze_row_shade, analyze_scale_menu, analyze_strings, analyze_tip, badge_text, bpm_text,
    edit_text, job_text, key_name, later_lines, nearest_note, note_card_focus, note_card_lines,
    pitch_picture_floor, popover_lines, readout_text, ruler_labels, scale_chip_text, scale_degrees,
    time_text, tuning_text, window_scale_label,
};
pub use analyze::{
    AnalyzeLaneChange, AnalyzeLaneEnd, AnalyzeMeter, AnalyzeTransportKey, AnalyzeTyping,
    AnalyzeTypingTarget, FLATTEN_SWEEP, analyze_edited_curve, analyze_transport_key, comp_with,
    flatten_readout_text, markers_from_cuts, with_marker_at, zoom_to,
};
pub use analyze::{
    CHORD_CANT_MOVE, CHORDS_TOGGLE, COPY_NOTES, COPY_SCALE, EDIT_HINT, KEEP_BENDS, LATER,
    LISTEN_ORIGINAL, MAKE_CLIP, PITCH_TOGGLE, RENDER_TO_CLIP, REVERT, SCALE_TOGGLE, SELECT_FIRST,
    WAVE_TOGGLE,
};
pub use analyze::{MAX_SHIFT, analyze_lane_message, ruler_step};
pub use analyze_pages::*;
pub use disgusting_beat::{
    DISGUSTING_BEAT_BEND_GRAB, DISGUSTING_BEAT_CANOPY, DISGUSTING_BEAT_GRAB,
    DISGUSTING_BEAT_MENU_ROW, DISGUSTING_BEAT_MENU_ROWS, DISGUSTING_BEAT_MENU_WIDTH,
    DISGUSTING_BEAT_SIZE, DisgustingBeatHit, DisgustingBeatLayout, DisgustingBeatMenu,
    DisgustingBeatSnap, DisgustingBeatTool, DisgustingBeatView, DisgustingBeatZoom, LaneView,
    bend_handle, bend_reach, bend_sign, canopy_head, disgusting_beat_hit, disgusting_beat_layout,
    disgusting_beat_menu_enabled, disgusting_beat_menu_label, disgusting_beat_menu_shape,
    disgusting_beat_menu_splits, disgusting_beat_readout, disgusting_beat_tip, freeze_slope,
    grabbed_point, grid_position, hold_points, lane_clear_rect, lane_length_rect, plot_area,
    point_position, rate_caption, split_twin,
};
pub use glide::{Glide, wheel_travel};
pub use lyrics::{
    LyricEditor, LyricKey, RESEARCH_BADGE, SingerRow, TRANSLATE_TERMS, TermsRow, language_name,
    line_text, neighbour, singer_menu_rows, terms_menu_rows, terms_menu_rows_with,
};
pub use master_meter::{
    MASTER_AXIS_LUFS, MASTER_BIG_STYLE, MASTER_GRAPH_FLOOR_LUFS, MASTER_HISTORY_LEN,
    MasterDeckLayout, MasterHistory, MasterMeterView, MasterTile, MeterBar, master_axis_label,
    master_big, master_hit, master_layout, master_lufs_y, master_measure_caption, master_status,
    master_strings, master_target_label, master_tiles, master_window_size,
};
pub use meter_view::{MeterView, grid_step};
pub use mixer::{
    CHAIN_DOT, CHAIN_DOT_GAP, FADER_DETENT_PX, FADER_SCALE_MARKS, InsertRowLayout, Jacks,
    MAX_FADER_DB, MAX_SEND_DB, MAX_STRIP_WIDTH, MIN_FADER_DB, MIN_PATCH_HEIGHT, MIN_SEND_DB,
    MIN_STRIP_WIDTH, MixerControl, MixerHit, MixerKey, MixerLayout, MixerRightClick,
    MixerStripLayout, MixerView, NamePress, OPTIONS_WIDTH, OptionsHit, PAN_DETENT_PX, PATCH_HEIGHT,
    SEND_KNOB_TRAVEL, STRIP_WIDTH, SendRowLayout, StripRoute, StripSources, TrackMenuRow,
    TrackOptionsLayout, cable_drop_target, cable_unplugs, fader_db_at, fader_y_of_db,
    fed_by_caption, format_gain_db, format_mix, format_pan, format_send_db, insert_mix_dial,
    mixer_cables, mixer_hit, mixer_key, mixer_layout, mixer_layout_for, mixer_layout_view,
    mixer_right_click, mixer_scale_style, mixer_zoomed, name_press, output_row_caption, pan_at,
    pan_x_of, patch_height_at, route_strip, send_knob_db, send_level_at, send_x_of_level,
    strip_drop_index, strip_sources, track_menu_rows, unity_fraction,
};
pub use note_clipboard::NoteClipboard;
pub use notepad::{
    NOTEPAD_BLANK, NOTEPAD_HINT, NOTEPAD_LEADING, NotepadHit, NotepadLayout, NotepadRow,
    NotepadView, notepad_column_of, notepad_columns, notepad_hit, notepad_index_at,
    notepad_index_of, notepad_layout, notepad_line_end, notepad_line_home, notepad_row_of,
    notepad_rows, notepad_scroll_to, notepad_scrollbar, notepad_step_page, notepad_step_row,
    notepad_text_px,
};
pub use notepad::{
    notepad_copy_text, notepad_cut, notepad_delete_line, notepad_delete_word,
    notepad_duplicate_line, notepad_indent, notepad_move_lines, notepad_outdent,
    notepad_paste_text, notepad_select_line, notepad_select_word,
};
pub use piano_roll::{
    Audition, DEFAULT_LANE_HEIGHT, DrawDrag, EdgeScroll, KEYBOARD_WIDTH, KeyStyle, LANE_PROPERTIES,
    LaneMenu, LaneProperty, MAX_LANE_FRACTION, MIN_LANE_HEIGHT, Modifiers, MouseButton,
    NAMED_KEYBOARD_WIDTH, NotePart, PATH_HANDLE_PX, PianoRoll, RollControl, RollEdit, RollHit,
    RollLayout, RollView, SNAP_DIVISIONS, SnapDivision, Tool, ToolbarLayout, clamp_to_grid,
    edge_scroll_rate, ghost_menu, hit_test, key_row, key_to_y, keyboard_width, keyboard_width_for,
    lane_baseline_y, lane_caption, lane_height_at, lane_menu_hit, lane_menu_layout,
    lane_value_of_y, lane_y_of_value, legato_edits, legato_edits_to, note_at_tick, note_marks,
    note_overlaps, path_handles, path_line, pitch_y, roll_layout, roll_layout_with_keys,
    roll_past_end, slice_cuts, slice_cuts_snapped, snap_caption, subdivision_unit, tick_to_x,
    toolbar_hit, toolbar_layout, tools_caption, velocity_of_y, velocity_to_y, visible_keys,
    visible_ticks, x_to_tick, y_to_key, zoom_x, zoom_y,
};
pub use preedit::{Composed, Preedit, compose};
pub use prefabs::{
    PrefabHit, PrefabLayout, PrefabRow, prefab_hit, prefab_layout,
    scroll_to_show as prefab_scroll_to_show,
};
pub use rack::{
    NEW_TRACK, NO_OUTPUT, RackHit, RackLayout, RackRow, RouteChoice, RouteMenu, output_menu_layout,
    rack_hit, rack_layout, rack_layout_at, route_label, route_menu_hit, route_menu_layout,
    route_menu_layout_excluding, route_tip, scroll_to_show, tab_at, tab_strip, without_route_chips,
};
pub use roll_scale::{
    RollScale, RowShade, ScaleMenuRow, find_scale_menu, roll_scale_columns, root_caption,
    root_menu, row_shade, scale_caption, scale_fit, scale_fit_paths, scale_fit_spans, scale_menu,
    scale_menu_with,
};
pub use share::{
    ALLOW, CHAT_ROWS, COPY_CODE, ChoicePromptLayout, FETCH_AGAIN, FOLLOW, FOLLOWING, JOIN_A_SONG,
    JOIN_INSTEAD, LEAVE_SESSION, MISSING_HERE, NOBODY_YET, PEER_COLOURS, PeerRowLayout,
    REMOVE_PEER, SAY_SOMETHING, SHARE_THIS_SONG, STOP_SHARING, ShareHit, SharePanelLayout,
    ShareRole, VIEW_ONLY, chat_rows, choice_prompt_hit, choice_prompt_layout, end_session_question,
    missing_more_words, peer_colour, share_chat_rows, share_dot, share_hit, share_panel_layout,
    share_panel_layout_full, share_panel_layout_with, share_panel_words, status_lines,
};
pub use share::{
    ASK_FIRST, BLOCK_PEER, LOCK_SESSION, PASSWORD_OFF, PASSWORD_ON, SHARE_WITH_PASSWORD, masked,
};
pub use singer_panel::{
    CARD_HEADING, FOOTNOTE_HEIGHT, SINGER_PANEL_PAD, SINGER_PANEL_SIZE, SINGER_PICTURE_HEIGHT,
    SINGER_PORTRAIT, SingerPanelButton, SingerPanelHit, SingerPanelLayout, TERMS_CHIP_WIDTH,
    language_chip_width, singer_footnote, singer_panel_hit, singer_panel_layout,
};
pub use singer_picker::{
    PORTRAIT_SIZE, PickerCard, PickerGroup, PickerHit, PickerMove, SingerPickerLayout,
    picker_filter, picker_filter_for, picker_move, singer_picker_hit, singer_picker_layout,
    singer_picker_layout_for,
};
pub use soundfont_suite::{
    SUITE_EDIT, SUITE_HEADER, SUITE_MAX_HEIGHT, SUITE_PAD, SUITE_PICTURE, SUITE_TABS, SUITE_WIDTH,
    SUITE_ZONE_ROW, SuiteCard, SuiteHit, SuiteLayout, SuitePage, SuiteTab, SuiteZoneRow,
    suite_controls, suite_drop_line, suite_fraction, suite_hit, suite_landing, suite_layout,
    suite_window_height,
};
pub use spring::{
    APPEAR_SECONDS, ListGlide, MAX_OVERSCROLL, PAGE_SCROLL_STEP, PageKey, PanCoast, SpringScroll,
    appear_alpha, toast_alpha,
};
pub use text_entry::{SystemClipboard, TextClipboard, TextEntry, TextKey, text_key};
pub use theme_editor::{
    LayerRowLayout, PALETTE_GROUPS, SHADER_EDITOR_DONE, SHADER_EDITOR_FINE, SHADER_EDITOR_TITLE,
    ShaderEditorHit, ShaderEditorLayout, THEME_EDITOR_ADD, THEME_EDITOR_CLOSE, THEME_EDITOR_CODE,
    THEME_EDITOR_NO_COLOUR, THEME_EDITOR_NO_LAYERS, THEME_EDITOR_OPACITY, THEME_EDITOR_SAVE,
    THEME_EDITOR_SPEED, THEME_EDITOR_STOPS, THEME_EDITOR_TABS, THEME_EDITOR_TITLE, ThemeEditorHit,
    ThemeEditorLayout, ThemeEditorTab, alpha_at, hue_at, palette_group, palette_label,
    palette_order, picker_colour, picker_point, shader_editor_hit, shader_editor_layout, slider_at,
    theme_editor_hit, theme_editor_layout, theme_editor_layout_scrolled,
};
pub use timeline::{
    ArrangeEdit, CLIP_HEADER_PX, ClipMenuRow, ClipOverlap, ClipPart, EDGE_REACH_PX, FadeAnatomy,
    FadeEnd, FadeGrip, MAGNET_PX, MAX_LANE_ROW, MAX_TIMELINE_PPT, MIN_LANE_ROW, MIN_TIMELINE_PPT,
    NOTE_PREVIEW_MIN_KEYS, Timeline, TimelineControl, TimelineHit, TimelineLayout, TimelineLine,
    TimelineTool, TimelineToolbar, TimelineView, arrival_row, clip_bands, clip_caption, clip_cuts,
    clip_grip, clip_menu, clip_menu_edits, clip_name_hit, clip_name_rect, clip_name_slot,
    clip_notes, clip_overlaps, clip_rect, clip_waveform, clip_waveform_core, content_end,
    content_fraction, content_ticks, fade_anatomy, fade_caption, fade_curve, fetching_caption,
    ghost_clip, ghost_clip_hint, ghost_pulse, lane_scroll_to_show, lane_switches, lane_to_y,
    lane_track_chip, loop_marks, slice_marks, time_selection, timeline_beat_labels, timeline_grab,
    timeline_grid_units, timeline_hit, timeline_layout, timeline_tick_to_x, timeline_toolbar_hit,
    timeline_toolbar_layout, timeline_visible_ticks, timeline_x_to_tick, timeline_zoom_x,
    timeline_zoom_y, visible_lanes, y_to_lane,
};
pub use timeline::{
    MeterPin, clip_meter_lines, key_flags, key_pins, meter_flags, meter_pins, stretch_caption,
    timeline_bar_numbers, timeline_grid_lines,
};
pub use tools::{
    TOOL_MENU, ToolAction, ToolControl, ToolKind, ToolMenuItem, ToolPress, ToolRow, Tools,
    ToolsDialog, pattern_cells, step_arrows, tools_dialog_hit, tools_dialog_layout,
    tools_dialog_place, tools_dialog_press, tools_dialog_size,
};
pub use tune::{
    KEYBOARD_FLOOR, KEYBOARD_HEIGHT, KEYBOARD_KEYS, KEYBOARD_OCTAVES, NO_MIDI, TRACE_SECONDS,
    TUNE_LOCK_CENTS, TUNE_SOURCE, TracePoint, TuneHit, TuneLayout, TuneListen, TunePaste, TuneView,
    VIEWPORT_FLOOR, VIEWPORT_HEIGHT, current_frame, key_click_mask, key_solo_mask, listen_caption,
    sung_class, target_class, trace_at, tune_caption, tune_hit, tune_keyboard_layout, tune_layout,
    tune_paste, tune_readout, tune_scale_text, tune_strings, viewport_points, viewport_rails,
};
pub use vocal_edit::{
    CurveScale, DEFAULT_GLIDE, HANDLE_SIZE, LaneStroke, NoteHandle, PHONEME_ROW_HEIGHT,
    PhonemeCell, PhonemeHit, StrokeMode, VOCAL_TAB_HEIGHT, VocalCurve, VocalNoteRow, VocalStrips,
    VocalTab, apply_note_row, carve_vocal_strips, curve_scale, curve_value_y, curve_y_value,
    drag_glide_position, drag_handle, note_handles, parse_phonemes, phoneme_cells, phoneme_hit,
    phoneme_suggestions, retime_phoneme, vibrato_wave, vocal_note_menu_rows, vocal_tab_at,
    vocal_tabs,
};
pub use vocal_pitch::{
    PitchBase, PitchCommand, PitchStroke, drawn_pitch, follow_note, frame_notes, nearest_in_scale,
    note_menu_anchor, pitch_edit_range, pitch_to_y, smooth_bend, snap_bend_to_scale, y_to_pitch,
};
pub use voicebank_page::{
    PAGE_ROW_HEIGHT, PageHit, PageRow, VoicebankPageLayout, VoicebankTab, voicebank_page_hit,
    voicebank_page_layout,
};
pub use welcome::{
    FOOTER_TEXT, JOIN_LABEL, LEARN_BUTTON, LEARN_DISMISS, LEARN_OFFER, LEARN_TAKE, LOGS_LABEL,
    NEW_PROJECT_LABEL, NOTHING_RECENT, OPEN_PROJECT_LABEL, PING_LINE_LEAD, PING_LINE_LINK,
    RECENT_HEADING, REPORT_LINK_LABEL, REPOSITORY_LABEL, REPOSITORY_URL, RecentRow, RestartMoment,
    SUPPORT_LINE_LAUNCH, SUPPORT_LINE_LEAD, SUPPORT_LINE_LINK, SUPPORT_LINE_SPACING_DAYS,
    SUPPORT_LINE_TEXT, SUPPORT_LINK_LABEL, StartLine, TITLE_HEIGHT, WEBSITE_LABEL, WEBSITE_URL,
    WHATS_NEW_LABEL, WelcomeCredit, WelcomeHit, WelcomeLayout, support_after_update_due,
    support_line_due, transfer_fraction, transfer_text, update_line, update_line_since,
    update_progress, update_restart_due, welcome_enter, welcome_hint, welcome_hit, welcome_layout,
    with_asio_credit, with_learn, with_recovery, with_support_line, with_whats_new_link,
};
