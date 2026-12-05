//! Built-in effects (FONTELLE_TDD.md §13.4). Each type here is DSP only — adapted
//! to the audio graph by `fontelle-engine::EffectNode`, which is what implements
//! `AudioNode`. This crate depends on `fontelle-dsp` only (§4.1).

// Every effect here walks its block as `for frame in 0..frames` and
// `for channel in 0..used`, indexing several parallel arrays by both — the
// bus, a per-channel filter, a per-channel held value. Clippy's
// `needless_range_loop` wants each of those as an iterator chain, which for
// two indices over four arrays is less readable than the loop it replaces,
// and this is the one crate where that shape is the whole job.
#![allow(clippy::needless_range_loop)]

mod bitcrush;
mod chorus;
mod compressor;
mod delay;
mod disgusting_beat;
mod distortion;
mod eq;
mod filter;
mod flanger;
mod fold;
mod gate;
mod hyper;
mod limiter;
mod lines;
mod master;
mod meters;
mod multiband;
mod phaser;
mod repitcher;
mod reverb;
mod shifter;
mod soften;
mod tune;
mod utility;
mod width;

pub use bitcrush::Bitcrush;
pub use chorus::Chorus;
pub use compressor::Compressor;
pub use delay::Delay;
pub use disgusting_beat::{DISGUSTING_BEAT_BUCKETS, DisgustingBeat, DisgustingBeatFrame};
pub use distortion::{Distortion, curve_at as distortion_curve_at};
pub use eq::ParametricEq;
pub use filter::Filter;
pub use flanger::Flanger;
pub use fold::{Fold, fold_curve_at};
pub use gate::Gate;
pub use hyper::Hyper;
pub use limiter::{Limiter, LimiterConfig};
pub use master::{
    MASTER_SILENT_LUFS, MAX_LOSS_MAKEUP_DB, MIN_HEARD_S, Master, MasterReading, SILENT_PEAK_DB,
    SongMeter,
};
pub use meters::{Oscilloscope, SpectrumAnalyser};
pub use multiband::Multiband;
pub use phaser::Phaser;
pub use repitcher::{Repitcher, RepitcherConfig};
pub use reverb::FdnReverb;
pub use shifter::Shifter;
pub use soften::Soften;
pub use tune::{NoteInput, Tune};
pub use utility::Utility;
pub use width::Width;
