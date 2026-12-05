//! What a Master insert's window reads: how loud it comes out, how far the
//! leveler is riding it, and how hard the ceiling held (Ty, 2026-11-12:
//! *"loudness readout on master would be good"*).
//!
//! `disgusting_beat_tap.rs`'s smaller sibling and the same honesty: relaxed
//! atomic stores, no lock, no allocation (INVARIANT 1). Shared through an
//! `Arc` the session keeps across a graph rebuild, so an open window does not
//! go back to silence when somebody adds a channel.
//!
//! It also holds **the song as heard** ([`SongMeter`]) — the leveler sets
//! one gain from it (Ty, 2026-11-13: *"raise the average of the song until
//! the average loudness is right"*), and a rebuilt node that started from
//! nothing would ride the song all over again — and a measure an export
//! **holds** for its second pass, beating the config.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use fontelle_fx::{MasterReading, SILENT_PEAK_DB, SongMeter};
use fontelle_types::MasterSong;

/// One Master insert's reading.
pub struct MasterTap {
    momentary: AtomicU32,
    short_term: AtomicU32,
    integrated: AtomicU32,
    level: AtomicU32,
    /// The most held since the window last read, so a short squash between
    /// two frames is still seen. The peak likewise.
    reduction: AtomicU32,
    peak: AtomicU32,
    correlation: AtomicU32,
    measured: AtomicBool,
    heard: AtomicU32,
    song: Arc<SongMeter>,
    /// `NaN` when nothing is held.
    held_lufs: AtomicU32,
    held_loss: AtomicU32,
    /// An export's first pass: the node holds unity gain.
    measuring: AtomicBool,
}

impl Default for MasterTap {
    fn default() -> Self {
        Self::new()
    }
}

impl MasterTap {
    pub fn new() -> Self {
        let silent = MasterReading::SILENT;
        let bits = |v: f32| AtomicU32::new(v.to_bits());
        Self {
            momentary: bits(silent.momentary_lufs),
            short_term: bits(silent.short_term_lufs),
            integrated: bits(silent.integrated_lufs),
            level: bits(silent.level_db),
            reduction: AtomicU32::new(0),
            peak: bits(SILENT_PEAK_DB),
            correlation: bits(0.0),
            measured: AtomicBool::new(false),
            heard: bits(0.0),
            song: Arc::new(SongMeter::new()),
            held_lufs: bits(f32::NAN),
            held_loss: bits(0.0),
            measuring: AtomicBool::new(false),
        }
    }

    /// **RT.** One block's reading. Single writer, so the most-helds need no
    /// compare-exchange loop.
    pub fn write(&self, reading: MasterReading) {
        let put = |slot: &AtomicU32, v: f32| slot.store(v.to_bits(), Ordering::Relaxed);
        let most = |slot: &AtomicU32, v: f32| {
            if v > f32::from_bits(slot.load(Ordering::Relaxed)) {
                slot.store(v.to_bits(), Ordering::Relaxed);
            }
        };
        put(&self.momentary, reading.momentary_lufs);
        put(&self.short_term, reading.short_term_lufs);
        put(&self.integrated, reading.integrated_lufs);
        put(&self.level, reading.level_db);
        most(&self.reduction, reading.reduction_db);
        most(&self.peak, reading.peak_db);
        put(&self.correlation, reading.correlation);
        self.measured.store(reading.measured, Ordering::Relaxed);
        put(&self.heard, reading.heard_s);
    }

    /// The window's read: the latest of everything, and the most the
    /// ceiling held and the loudest peak since the last read.
    pub fn read(&self) -> MasterReading {
        let get = |slot: &AtomicU32| f32::from_bits(slot.load(Ordering::Relaxed));
        MasterReading {
            momentary_lufs: get(&self.momentary),
            short_term_lufs: get(&self.short_term),
            integrated_lufs: get(&self.integrated),
            level_db: get(&self.level),
            reduction_db: f32::from_bits(self.reduction.swap(0, Ordering::Relaxed)),
            peak_db: f32::from_bits(self.peak.swap(SILENT_PEAK_DB.to_bits(), Ordering::Relaxed)),
            correlation: get(&self.correlation),
            measured: self.measured.load(Ordering::Relaxed),
            heard_s: get(&self.heard),
        }
    }

    /// The song as heard, kept here across graph rebuilds.
    pub fn song_meter(&self) -> Arc<SongMeter> {
        Arc::clone(&self.song)
    }

    /// The song as heard, once enough of it has been.
    pub fn song(&self) -> Option<MasterSong> {
        self.song.song()
    }

    /// Holds `song` for the node to set its gain from, over the config —
    /// an export's second pass. `None` lets go.
    pub fn hold_song(&self, song: Option<MasterSong>) {
        let (lufs, loss) = song.map_or((f32::NAN, 0.0), |s| (s.lufs, s.loss_db));
        self.held_loss.store(loss.to_bits(), Ordering::Relaxed);
        self.held_lufs.store(lufs.to_bits(), Ordering::Relaxed);
    }

    /// Holds the node at unity gain while a render measures the song.
    pub fn set_measuring(&self, measuring: bool) {
        self.measuring.store(measuring, Ordering::Relaxed);
    }

    /// **RT.** Whether a render is measuring through it.
    pub fn measuring(&self) -> bool {
        self.measuring.load(Ordering::Relaxed)
    }

    /// **RT.** What is held, if anything.
    pub fn held_song(&self) -> Option<MasterSong> {
        let lufs = f32::from_bits(self.held_lufs.load(Ordering::Relaxed));
        (!lufs.is_nan()).then(|| MasterSong {
            lufs,
            loss_db: f32::from_bits(self.held_loss.load(Ordering::Relaxed)),
        })
    }
}
