//! Audio graph, transport, voice management, mixer topology, device I/O
//! (FONTELLE_TDD.md §5-6). Owns the RT thread. INVARIANT 1: the RT thread never
//! allocates, locks, blocks, or performs a syscall — enforced in debug/test builds
//! by [`rt_guard::RtGuardAllocator`].

mod analyze_capture;
mod audio_input;
mod device;
mod device_format;
mod disgusting_beat_channel;
mod disgusting_beat_tap;
mod effect_channel;
mod graph;
mod graph_channel;
mod input_monitor;
mod key_tap;
mod live;
mod master_tap;
mod nodes;
mod output;
mod output_asio;
mod pipewire;
mod plugin_node;
#[cfg(target_os = "linux")]
pub mod rt_budget;
mod rt_guard;
mod sequenced_notes;
mod spectrum_tap;
mod study_player;
mod timeline_channel;
mod transport;
mod tune_tap;
mod vocal;
#[cfg(windows)]
mod wasapi;

pub use analyze_capture::{
    AnalyzeCapture, AnalyzeCaptureEvent, AnalyzeCaptureNode, AnalyzeTapPoint,
};
pub use audio_input::{InputCapture, InputReader, InputTap, InputWriter, input_capture_channel};
pub use device::{AudioDevice, BLOCK_SIZE, DeviceError};
pub use device_format::{DeviceFormat, device_sample};
pub use disgusting_beat_channel::{
    DisgustingBeatControls, DisgustingBeatSource, disgusting_beat_channel,
};
pub use disgusting_beat_tap::{DisgustingBeatTap, DisgustingBeatView};
pub use effect_channel::{EffectControls, EffectSource, effect_channel};
pub use fontelle_fx::LimiterConfig;
pub use graph::{
    AudioNode, BufferPool, CompiledGraph, ParamSet, PrepareContext, ProcessContext, ScheduledNode,
};
pub use graph_channel::{GRAPH_QUEUE_CAPACITY, GraphPublisher, GraphSource, graph_channel};
pub use input_monitor::{InputMonitor, MonitorNode};
pub use key_tap::{KeyTap, KeyTapNode};
pub use live::{
    CAPTURE_CAPACITY, CaptureReader, CaptureWriter, IdleGate, LIVE_PORT_CAPACITY, LIVE_PORT_COUNT,
    LiveEventPorts, LiveEventSource, LivePort, live_capture_channel, live_event_channel,
};
pub use master_tap::MasterTap;
pub use nodes::{
    AudioClipNode, BusSumNode, CHANNEL_GAIN_MAX_DB, CHANNEL_GAIN_MIN_DB, DelayNode, EffectNode,
    GAIN_MAX_DB, GAIN_MIN_DB, HeldKeys, MAX_HELD_KEYS, MasterMeter, MasterNode, Metronome,
    MetronomeNode, MixerTrackNode, SEND_MIN_DB, SamplerNode, SendControls, SendNode, TrackControls,
    VoiceMeter, insert_latency_samples, max_insert_latency_samples,
};
pub use output::{
    ASIO_HELPER_HOST, AudioOutput, CallbackSlot, DEFAULT_OUTPUT_BUFFER, EXCLUSIVE_AUTOMATIC,
    LOW_LATENCY_AUTOMATIC, OutputChoice, OutputHealth, OutputStats, OutputStatus,
    WASAPI_EXCLUSIVE_HOST, WASAPI_LOW_LATENCY_HOST, asio_driver_names, asio_helper_path, declick,
    default_output_host_name, latency_label, low_latency_period, open_asio_panel,
    output_buffer_sizes, output_device_names, output_host_names,
};
#[cfg(target_os = "linux")]
pub use pipewire::PipeWireInput;
pub use pipewire::{
    PipeWireSource, drop_off_thread, find_pipewire_source, parse_pipewire_default_source,
    parse_pipewire_sources, pipewire_default_source, pipewire_pcm, pipewire_sources, source_menu,
};
pub use plugin_node::{INVALID_AUDIO_FOR, PluginNode, PluginRole, plugin_transport};
pub use rt_guard::{
    RtGuardAllocator, current_thread_is_rt, mark_current_thread_rt, unmark_current_thread_rt,
    with_rt_thread,
};
pub use sequenced_notes::SequencedNotes;
pub use spectrum_tap::SpectrumTap;
pub use study_player::{StudyAudio, StudyPlayer, StudyPlayerNode};
pub use timeline_channel::{TimelinePublisher, TimelineSource, timeline_channel};
pub use transport::{
    Clicks, MAX_CLICKS, SEEK_FADE_FRAMES, SEEK_SPACING_FRAMES, Step, Transport, TransportReader,
    TransportSnapshot, TransportState,
};
pub use tune_tap::{TUNE_TRACE_FRAMES, TuneTap};
pub use vocal::{SungPhrase, VocalNode, VocalPlayer, VocalTable};
