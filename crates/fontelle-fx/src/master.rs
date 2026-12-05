//! Master: the mastering chain in one insert. The config and why it is
//! shaped as it is are `fontelle_types::MasterConfig`'s; this is the sound.
//!
//! Built from the effects that already exist and are already measured — the
//! parametric EQ for the clean-up and the tone, the compressor for the glue,
//! Width for the space, the look-ahead limiter for the ceiling — with three
//! things of its own: the bass's harmonics for small speakers, the leveler
//! that rides the gain to a loudness, and the checks.
//!
//! **The leveler is one gain for the whole song** (Ty, 2026-11-13: *"the
//! master shouldnt be raising quiet intros and stuff it needs to work how
//! people would expect and want it to like raise the average of the song
//! until the average loudness is right"*). It used to ride a 0.6 s window,
//! which lifted every quiet intro by 19 dB and slammed the limiter when the
//! chorus came. Now it is what a mastering engineer does: measure the song's
//! integrated loudness the way a streaming service will (ITU-R BS.1770,
//! gated, so the quiet parts do not drag the average down), and set the one
//! gain that puts that average on the target — the intro stays as far under
//! the chorus as it was mixed.
//!
//! What it measures the song by, first that holds:
//!
//! 1. a measure held for it (`hold_song`) — an export's second pass;
//! 2. the config's `song` — the last whole-song measure, saved with it;
//! 3. what it has heard while playing ([`SongMeter`]), once it has heard
//!    [`MIN_HEARD_S`] of sound — moving slowly, and never forgetting it on a
//!    transport stop or a graph rebuild.
//!
//! The ceiling takes some of a big gain back; the measure says how much on
//! average (`MasterSong::loss_db`) and up to [`MAX_LOSS_MAKEUP_DB`] of it is
//! made up.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use fontelle_dsp::{SvfFilter, SvfMode};
use fontelle_types::{
    BandChannel, BandType, CompressorConfig, DetectionMode, EqConfig, MasterCheck, MasterConfig,
    MasterSong, WidthConfig,
};

use crate::{Compressor, Limiter, LimiterConfig, ParametricEq, Width};

const MAX_CHANNELS: usize = 2;

/// The leveler's reach either way, in dB: a song more than this far from its
/// target is somebody's choice, not a level to fix.
const MAX_LEVEL_DB: f32 = 24.0;

/// How much sound the leveler hears, playing, before it trusts what it has
/// heard enough to move, in seconds.
pub const MIN_HEARD_S: f32 = 3.0;

/// The most of the ceiling's take-back the leveler makes up, in dB. More
/// would chase a target the limiter cannot reach by limiting harder.
pub const MAX_LOSS_MAKEUP_DB: f32 = 3.0;

/// How fast the gain moves, in dB a second: playing on what it has heard,
/// slowly, because that measure is still growing; on a measure, quickly,
/// because the only thing that moves it then is somebody turning the target.
const LIVE_DB_PER_S: f32 = 2.0;
const MEASURED_DB_PER_S: f32 = 12.0;

/// BS.1770's blocks: 400 ms, on a 100 ms hop; short-term is 3 s.
const HOP_S: f32 = 0.1;
const BLOCK_HOPS: usize = 4;
const SHORT_TERM_HOPS: usize = 30;

/// How long what was heard is remembered while playing, in seconds of
/// sound: the old parts of a song that has since been edited fade out.
const MEMORY_S: f32 = 600.0;

/// The meter's bins: a tenth of a LU from the absolute gate up.
const GATE_LUFS: f32 = -70.0;
const BIN_LU: f32 = 0.1;
const BINS: usize = 800;

/// Where *small speakers* takes the bass from, and where it puts its
/// harmonics.
const BASS_CORNER_HZ: f32 = 130.0;
const HARMONICS_LOW_HZ: f32 = 140.0;
const HARMONICS_HIGH_HZ: f32 = 900.0;

/// A biquad, for the K-weighting's two stages (RBJ cookbook form).
#[derive(Debug, Clone, Copy, Default)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    fn high_shelf(sample_rate: f32, hz: f32, gain_db: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w = std::f32::consts::TAU * hz / sample_rate;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / 2.0 * std::f32::consts::SQRT_2;
        let sq = 2.0 * a.sqrt() * alpha;
        let a0 = (a + 1.0) - (a - 1.0) * cos + sq;
        Self::normalised(
            [
                a * ((a + 1.0) + (a - 1.0) * cos + sq),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                a * ((a + 1.0) + (a - 1.0) * cos - sq),
            ],
            [
                a0,
                2.0 * ((a - 1.0) - (a + 1.0) * cos),
                (a + 1.0) - (a - 1.0) * cos - sq,
            ],
        )
    }

    fn high_pass(sample_rate: f32, hz: f32, q: f32) -> Self {
        let w = std::f32::consts::TAU * hz / sample_rate;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / (2.0 * q);
        Self::normalised(
            [(1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0],
            [1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        )
    }

    fn normalised(b: [f32; 3], a: [f32; 3]) -> Self {
        Self {
            b: [b[0] / a[0], b[1] / a[0], b[2] / a[0]],
            a: [a[1] / a[0], a[2] / a[0]],
            z: [0.0; 2],
        }
    }

    /// Transposed direct form II.
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// What a Master has heard of the song while playing: BS.1770's gated
/// blocks as two histograms, one of what goes into the leveler and one of
/// what comes out of the ceiling referred back to before the gain — the
/// difference is what the ceiling took.
///
/// Atomics with a single writer (the audio thread) so it can be shared:
/// the session keeps it in the insert's `MasterTap` across graph rebuilds,
/// and a transport stop does not touch it (INVARIANT 1: no lock, no
/// allocation after `new`).
pub struct SongMeter {
    input: Box<[AtomicU32]>,
    output: Box<[AtomicU32]>,
}

impl Default for SongMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl SongMeter {
    pub fn new() -> Self {
        let bins = || (0..BINS).map(|_| AtomicU32::new(0)).collect::<Box<[_]>>();
        Self {
            input: bins(),
            output: bins(),
        }
    }

    /// **RT.** One 400 ms block: what went in and what came out (already
    /// referred back by the gain). Older blocks fade by [`MEMORY_S`].
    fn add(&self, input_lufs: f32, output_lufs: f32) {
        if input_lufs <= GATE_LUFS {
            return;
        }
        let fade = (-HOP_S / MEMORY_S).exp();
        for bins in [&self.input, &self.output] {
            for bin in bins.iter() {
                let w = f32::from_bits(bin.load(Ordering::Relaxed));
                if w > 0.0 {
                    bin.store((w * fade).to_bits(), Ordering::Relaxed);
                }
            }
        }
        for (bins, lufs) in [(&self.input, input_lufs), (&self.output, output_lufs)] {
            if lufs > GATE_LUFS {
                let bin = &bins[bin_of(lufs)];
                let w = f32::from_bits(bin.load(Ordering::Relaxed));
                bin.store((w + 1.0).to_bits(), Ordering::Relaxed);
            }
        }
    }

    /// Seconds of sound heard (what passed the absolute gate), faded.
    pub fn heard_s(&self) -> f32 {
        self.input
            .iter()
            .map(|b| f32::from_bits(b.load(Ordering::Relaxed)))
            .sum::<f32>()
            * HOP_S
    }

    /// The song as heard, once enough of it has been.
    pub fn song(&self) -> Option<MasterSong> {
        if self.heard_s() < MIN_HEARD_S {
            return None;
        }
        let lufs = integrated(&self.input)?;
        let out = integrated(&self.output).unwrap_or(lufs);
        Some(MasterSong {
            lufs,
            loss_db: (lufs - out).max(0.0),
        })
    }

    /// The song's loudness as it comes out of the ceiling, before the gain.
    pub fn output_integrated(&self) -> Option<f32> {
        integrated(&self.output)
    }

    /// Forgets the song.
    pub fn clear(&self) {
        for bin in self.input.iter().chain(self.output.iter()) {
            bin.store(0, Ordering::Relaxed);
        }
    }
}

fn bin_of(lufs: f32) -> usize {
    (((lufs - GATE_LUFS) / BIN_LU) as usize).min(BINS - 1)
}

fn bin_power(index: usize) -> f64 {
    let lufs = GATE_LUFS + (index as f32 + 0.5) * BIN_LU;
    10f64.powf(f64::from(lufs + 0.691) / 10.0)
}

fn power_lufs(power: f64) -> f32 {
    (-0.691 + 10.0 * power.max(1e-20).log10()) as f32
}

/// BS.1770-4's integrated loudness of one histogram: the mean power of the
/// blocks over the absolute gate, then of those within 10 LU of that.
fn integrated(bins: &[AtomicU32]) -> Option<f32> {
    let weight = |i: usize| f64::from(f32::from_bits(bins[i].load(Ordering::Relaxed)));
    let mean_from = |first: usize| {
        // Each bin a tenth of a LU up from the last: a multiply rather than
        // a power per bin, ten times a second on the audio thread.
        let step = 10f64.powf(f64::from(BIN_LU) / 10.0);
        let (mut sum, mut count, mut power) = (0.0, 0.0, bin_power(first));
        for i in first..BINS {
            let w = weight(i);
            sum += w * power;
            count += w;
            power *= step;
        }
        (count > 0.0).then(|| sum / count)
    };
    let absolute = power_lufs(mean_from(0)?);
    let gate = absolute - 10.0;
    let first = if gate <= GATE_LUFS {
        0
    } else {
        bin_of(gate) + 1
    };
    Some(power_lufs(mean_from(first.min(BINS - 1))?))
}

/// The quietest a reading says, in LUFS: below it the master is silent.
pub const MASTER_SILENT_LUFS: f32 = -70.0;

/// What a Master is doing, for its window (Ty, 2026-11-12: *"loudness
/// readout on master would be good"*).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MasterReading {
    /// How loud it comes out over the last 400 ms (BS.1770's momentary).
    pub momentary_lufs: f32,
    /// Over the last 3 s (short-term) — what a loudness meter's needle is.
    pub short_term_lufs: f32,
    /// The song's loudness as it comes out: what a streaming service would
    /// measure the export at.
    pub integrated_lufs: f32,
    /// The leveler's gain, in dB: up is positive.
    pub level_db: f32,
    /// The most the ceiling held it down since the last reading, in
    /// positive dB.
    pub reduction_db: f32,
    /// The loudest sample out since the last reading, in dBFS.
    pub peak_db: f32,
    /// Left against right over the last 400 ms: 1 the same, 0 unrelated, −1
    /// one the other upside down (gone in mono).
    pub correlation: f32,
    /// Whether the gain is set from a whole-song measure (`song` or a held
    /// one) rather than from what it has heard so far.
    pub measured: bool,
    /// Seconds of the song it has heard while playing.
    pub heard_s: f32,
}

impl MasterReading {
    /// Nothing played yet.
    pub const SILENT: Self = Self {
        momentary_lufs: MASTER_SILENT_LUFS,
        short_term_lufs: MASTER_SILENT_LUFS,
        integrated_lufs: MASTER_SILENT_LUFS,
        level_db: 0.0,
        reduction_db: 0.0,
        peak_db: SILENT_PEAK_DB,
        correlation: 0.0,
        measured: false,
        heard_s: 0.0,
    };
}

/// The quietest peak a reading says, in dBFS.
pub const SILENT_PEAK_DB: f32 = -90.0;

/// The mastering chain. See the module.
pub struct Master {
    sample_rate: f32,
    eq: ParametricEq,
    eq_config: EqConfig,
    compressor: Compressor,
    width: Width,
    limiter: Limiter,
    limiter_config: LimiterConfig,
    // ---- small speakers
    bass: SvfFilter,
    harmonics_high: [SvfFilter; 2],
    harmonics_low: [SvfFilter; 2],
    // ---- the leveler
    /// K-weighting for what goes in (`*_in`) and what comes out.
    k_shelf: [Biquad; MAX_CHANNELS],
    k_high: [Biquad; MAX_CHANNELS],
    k_shelf_in: [Biquad; MAX_CHANNELS],
    k_high_in: [Biquad; MAX_CHANNELS],
    level_db: f32,
    song_meter: Arc<SongMeter>,
    held: Option<MasterSong>,
    /// The config's measure, as the last block saw it.
    config_song: Option<MasterSong>,
    /// The next block lands on its gain at once: just prepared or reset.
    snap: bool,
    /// An export's first pass: unity gain, so the song is measured as it is.
    measuring: bool,
    /// What the song meter says, read once a hop rather than every block:
    /// the song as heard, its loudness out of the ceiling, how much heard.
    live_song: Option<MasterSong>,
    live_out: Option<f32>,
    live_heard_s: f32,
    // ---- the hops: running sums, and the last hops' powers
    hop_frames: usize,
    hop_at_in: usize,
    hop_at_out: usize,
    sum_in: f64,
    sum_out: f64,
    sum_lr: f64,
    sum_ll: f64,
    sum_rr: f64,
    /// Input hops finished but not yet met by their output hop.
    pending_in: [f64; 8],
    pending: usize,
    hops_in: [f64; BLOCK_HOPS],
    hops_out: [f64; SHORT_TERM_HOPS],
    hops_corr: [[f64; 3]; BLOCK_HOPS],
    hop_index: usize,
    hops_seen: usize,
    peak: f32,
    // ---- the checks
    check_filters: [[SvfFilter; 4]; MAX_CHANNELS],
}

impl Default for Master {
    fn default() -> Self {
        Self::new()
    }
}

impl Master {
    pub fn new() -> Self {
        Self {
            sample_rate: 48_000.0,
            eq: ParametricEq::new(),
            eq_config: EqConfig::new(),
            compressor: Compressor::new(),
            width: Width::new(),
            limiter: Limiter::new(),
            limiter_config: LimiterConfig::default(),
            bass: SvfFilter::new(),
            harmonics_high: [SvfFilter::new(), SvfFilter::new()],
            harmonics_low: [SvfFilter::new(), SvfFilter::new()],
            k_shelf: [Biquad::default(); MAX_CHANNELS],
            k_high: [Biquad::default(); MAX_CHANNELS],
            k_shelf_in: [Biquad::default(); MAX_CHANNELS],
            k_high_in: [Biquad::default(); MAX_CHANNELS],
            level_db: 0.0,
            song_meter: Arc::new(SongMeter::new()),
            held: None,
            config_song: None,
            snap: true,
            measuring: false,
            live_song: None,
            live_out: None,
            live_heard_s: 0.0,
            hop_frames: 4_800,
            hop_at_in: 0,
            hop_at_out: 0,
            sum_in: 0.0,
            sum_out: 0.0,
            sum_lr: 0.0,
            sum_ll: 0.0,
            sum_rr: 0.0,
            pending_in: [0.0; 8],
            pending: 0,
            hops_in: [0.0; BLOCK_HOPS],
            hops_out: [0.0; SHORT_TERM_HOPS],
            hops_corr: [[0.0; 3]; BLOCK_HOPS],
            hop_index: 0,
            hops_seen: 0,
            peak: 0.0,
            check_filters: Default::default(),
        }
    }

    /// The only place that allocates (the limiter's line).
    pub fn prepare(&mut self, sample_rate: f32, config: &MasterConfig) {
        self.sample_rate = sample_rate.max(1.0);
        self.eq.prepare(self.sample_rate);
        self.compressor.prepare(self.sample_rate);
        self.width.prepare(self.sample_rate);
        self.limiter_config = limiter_config(config);
        self.limiter.prepare(self.sample_rate, &self.limiter_config);
        for c in 0..MAX_CHANNELS {
            self.k_shelf[c] = Biquad::high_shelf(self.sample_rate, 1_681.97, 3.999_84);
            self.k_high[c] = Biquad::high_pass(self.sample_rate, 38.135, 0.500_33);
            self.k_shelf_in[c] = self.k_shelf[c];
            self.k_high_in[c] = self.k_high[c];
        }
        self.hop_frames = ((self.sample_rate * HOP_S) as usize).max(1);
        self.reset();
    }

    /// Hears the song into `meter` — one the session keeps across graph
    /// rebuilds, so a new Master remembers what the last one heard.
    pub fn share_song_meter(&mut self, meter: Arc<SongMeter>) {
        self.song_meter = meter;
    }

    /// Sets the gain from `song` whatever the config says — an export's
    /// second pass, holding its first pass's measure.
    pub fn hold_song(&mut self, song: Option<MasterSong>) {
        if self.held != song {
            self.held = song;
            self.snap = true;
        }
    }

    /// Holds the gain at unity while the song is measured — an export's
    /// first pass — and lets go after.
    pub fn set_measuring(&mut self, measuring: bool) {
        if self.measuring != measuring {
            self.measuring = measuring;
            self.snap = true;
        }
    }

    /// The song as heard while playing, once enough has been.
    pub fn song_measure(&self) -> Option<MasterSong> {
        self.song_meter.song()
    }

    pub fn reset(&mut self) {
        self.eq.reset();
        self.compressor.reset();
        self.width.reset();
        self.limiter.reset();
        self.bass.reset();
        for f in self
            .harmonics_high
            .iter_mut()
            .chain(self.harmonics_low.iter_mut())
        {
            f.reset();
        }
        for c in 0..MAX_CHANNELS {
            for k in [
                &mut self.k_shelf[c],
                &mut self.k_high[c],
                &mut self.k_shelf_in[c],
                &mut self.k_high_in[c],
            ] {
                k.z = [0.0; 2];
            }
            for f in &mut self.check_filters[c] {
                f.reset();
            }
        }
        // The hops start again; **the song does not** — a stop is not an
        // edit, and playing again from anywhere is the same song.
        self.hop_at_in = 0;
        self.hop_at_out = 0;
        self.sum_in = 0.0;
        self.sum_out = 0.0;
        self.sum_lr = 0.0;
        self.sum_ll = 0.0;
        self.sum_rr = 0.0;
        self.pending = 0;
        self.hops_in = [0.0; BLOCK_HOPS];
        self.hops_out = [0.0; SHORT_TERM_HOPS];
        self.hops_corr = [[0.0; 3]; BLOCK_HOPS];
        self.hops_seen = 0;
        self.peak = 0.0;
        self.read_song_meter();
        self.snap = true;
    }

    /// The song meter's answers, kept for a hop.
    fn read_song_meter(&mut self) {
        self.live_song = self.song_meter.song();
        self.live_out = self.song_meter.output_integrated();
        self.live_heard_s = self.song_meter.heard_s();
    }

    /// The limiter's look-ahead: the whole chain's latency.
    pub fn latency_samples(&self) -> u32 {
        self.limiter.latency_samples()
    }

    /// The leveler's gain now, in dB — for a meter.
    pub fn level_db(&self) -> f32 {
        self.level_db
    }

    /// What it is doing now. Takes the ceiling's most-held and the peak, so
    /// each reading says what happened since the last one.
    pub fn reading(&mut self) -> MasterReading {
        // The last `n` hops' mean power, newest first round the ring — no
        // collecting: this runs on the audio thread every block.
        let seen = self.hops_seen;
        let at = self.hop_index;
        let recent = |n: usize, hops: &[f64]| -> f32 {
            let n = n.min(seen);
            if n == 0 {
                return MASTER_SILENT_LUFS;
            }
            let len = hops.len();
            let sum: f64 = (0..n).map(|k| hops[(at + len - 1 - k) % len]).sum();
            power_lufs(sum / n as f64).max(MASTER_SILENT_LUFS)
        };
        let momentary = recent(BLOCK_HOPS, &self.hops_out);
        let short_term = recent(SHORT_TERM_HOPS, &self.hops_out);
        let [lr, ll, rr] = self
            .hops_corr
            .iter()
            .fold([0.0; 3], |a, h| [a[0] + h[0], a[1] + h[1], a[2] + h[2]]);
        let correlation = if ll > 1e-12 && rr > 1e-12 {
            (lr / (ll * rr).sqrt()).clamp(-1.0, 1.0) as f32
        } else {
            0.0
        };
        let integrated = self.live_out.map_or(MASTER_SILENT_LUFS, |out| {
            (out + self.level_db).max(MASTER_SILENT_LUFS)
        });
        let peak = std::mem::take(&mut self.peak);
        MasterReading {
            momentary_lufs: momentary,
            short_term_lufs: short_term,
            integrated_lufs: integrated,
            level_db: self.level_db,
            reduction_db: self.limiter.take_max_reduction_db(),
            peak_db: if peak > 0.0 {
                (20.0 * peak.log10()).max(SILENT_PEAK_DB)
            } else {
                SILENT_PEAK_DB
            },
            correlation,
            measured: self.held.is_some() || self.config_song.is_some(),
            heard_s: self.live_heard_s,
        }
    }

    pub fn process(&mut self, channels: &mut [&mut [f32]], config: &MasterConfig) {
        if channels.is_empty() {
            return;
        }
        let frames = channels[0].len();
        let sr = self.sample_rate;

        // 1 and 2: clean and tone, as eight EQ bands.
        write_eq(&mut self.eq_config, config);
        self.eq.process(channels, &self.eq_config);

        // 3: glue.
        if config.glue > 0.0 {
            self.compressor
                .process(channels, None, &compressor_config(config));
        }

        // 4: space.
        self.width.process(channels, &width_config(config));

        // 5: the bass's harmonics, for speakers that cannot play the bass.
        if config.small_speakers > 0.0 {
            let amount = config.small_speakers / 100.0;
            let low = SvfFilter::coeffs(SvfMode::Lowpass, BASS_CORNER_HZ, 0.707, 0.0, sr);
            let hp = SvfFilter::coeffs(SvfMode::Highpass, HARMONICS_LOW_HZ, 0.707, 0.0, sr);
            let lp = SvfFilter::coeffs(SvfMode::Lowpass, HARMONICS_HIGH_HZ, 0.707, 0.0, sr);
            for i in 0..frames {
                let mid = if channels.len() > 1 {
                    (channels[0][i] + channels[1][i]) * 0.5
                } else {
                    channels[0][i]
                };
                let bass = self.bass.process(mid, &low);
                // A rectifier and a soft clip: the second harmonic and the
                // odd ones above it, which is what the ear rebuilds a
                // missing fundamental from.
                let driven = (bass * 6.0).tanh() * 0.5 + bass.abs() * 1.5;
                let mut h = driven;
                for f in &mut self.harmonics_high {
                    h = f.process(h, &hp);
                }
                for f in &mut self.harmonics_low {
                    h = f.process(h, &lp);
                }
                let add = h * amount * 1.6;
                for channel in channels.iter_mut() {
                    channel[i] += add;
                }
            }
        }

        // 6: what goes into the leveler, the leveler's gain, the ceiling,
        // and what comes out.
        self.measure_in(channels);
        let gain = 10f32.powf(self.level_db / 20.0);
        if (gain - 1.0).abs() > 1e-6 {
            for channel in channels.iter_mut() {
                for v in channel.iter_mut() {
                    *v *= gain;
                }
            }
        }
        self.limiter_config = limiter_config(config);
        self.limiter.process(channels, None, &self.limiter_config);
        self.measure_out(channels);
        self.config_song = config.song;
        self.steer(config, frames as f32 / sr);

        // The checks, last: what a mono system, a phone or a laptop makes of
        // the master. For listening — Off is the only setting worth exporting.
        self.check(channels, config.check);
    }

    /// The K-weighted power of what goes into the leveler, summed into the
    /// hop; a finished hop waits for its output hop in `pending_in`.
    fn measure_in(&mut self, channels: &[&mut [f32]]) {
        let frames = channels[0].len();
        // A mono insert measures its one side as both, as BS.1770 sums them.
        let sides = if channels.len() > 1 { 1.0 } else { 2.0 };
        for i in 0..frames {
            let mut power = 0.0f64;
            for (c, channel) in channels.iter().enumerate().take(MAX_CHANNELS) {
                let k = self.k_high_in[c].process(self.k_shelf_in[c].process(channel[i]));
                power += f64::from(k * k);
            }
            self.sum_in += power * sides;
            self.hop_at_in += 1;
            if self.hop_at_in >= self.hop_frames {
                if self.pending < self.pending_in.len() {
                    self.pending_in[self.pending] = self.sum_in / self.hop_frames as f64;
                    self.pending += 1;
                }
                self.sum_in = 0.0;
                self.hop_at_in = 0;
            }
        }
    }

    /// What comes out of the ceiling: loudness, peak and correlation, per
    /// hop; at each hop's end the 400 ms block goes to the song meter.
    fn measure_out(&mut self, channels: &[&mut [f32]]) {
        let frames = channels[0].len();
        let stereo = channels.len() > 1;
        let sides = if stereo { 1.0 } else { 2.0 };
        for i in 0..frames {
            let l = channels[0][i];
            let r = if stereo { channels[1][i] } else { l };
            self.peak = self.peak.max(l.abs()).max(r.abs());
            let mut power = 0.0f64;
            for (c, channel) in channels.iter().enumerate().take(MAX_CHANNELS) {
                let k = self.k_high[c].process(self.k_shelf[c].process(channel[i]));
                power += f64::from(k * k);
            }
            self.sum_out += power * sides;
            self.sum_lr += f64::from(l * r);
            self.sum_ll += f64::from(l * l);
            self.sum_rr += f64::from(r * r);
            self.hop_at_out += 1;
            if self.hop_at_out >= self.hop_frames {
                self.finish_hop();
            }
        }
    }

    fn finish_hop(&mut self) {
        let n = self.hop_frames as f64;
        let input = if self.pending > 0 {
            let first = self.pending_in[0];
            self.pending_in.copy_within(1..self.pending, 0);
            self.pending -= 1;
            first
        } else {
            0.0
        };
        let slot_in = self.hops_seen % BLOCK_HOPS;
        self.hops_in[slot_in] = input;
        self.hops_out[self.hop_index] = self.sum_out / n;
        self.hops_corr[slot_in] = [self.sum_lr / n, self.sum_ll / n, self.sum_rr / n];
        self.hop_index = (self.hop_index + 1) % SHORT_TERM_HOPS;
        self.hops_seen += 1;
        self.sum_out = 0.0;
        self.sum_lr = 0.0;
        self.sum_ll = 0.0;
        self.sum_rr = 0.0;
        self.hop_at_out = 0;
        if self.hops_seen >= BLOCK_HOPS {
            let block_in = self.hops_in.iter().sum::<f64>() / BLOCK_HOPS as f64;
            let block_out = (0..BLOCK_HOPS)
                .map(|k| {
                    self.hops_out[(self.hop_index + SHORT_TERM_HOPS - 1 - k) % SHORT_TERM_HOPS]
                })
                .sum::<f64>()
                / BLOCK_HOPS as f64;
            // The output referred back to before the gain, so the two
            // histograms differ by what the ceiling took and nothing else.
            self.song_meter
                .add(power_lufs(block_in), power_lufs(block_out) - self.level_db);
        }
        self.read_song_meter();
    }

    /// The gain the song wants, from the first measure that holds.
    fn wanted(&self, config: &MasterConfig) -> Option<(f32, bool)> {
        let gain = |song: MasterSong| {
            config.target_lufs - song.lufs + song.loss_db.min(MAX_LOSS_MAKEUP_DB)
        };
        if let Some(song) = self.held.or(config.song) {
            return Some((gain(song), true));
        }
        self.live_song.map(|song| (gain(song), false))
    }

    /// One block's move of the gain toward what the song wants.
    fn steer(&mut self, config: &MasterConfig, dt: f32) {
        if self.measuring {
            self.level_db = 0.0;
            return;
        }
        if !config.auto_level {
            // Off: back to unity, without a jump.
            self.level_db *= (-dt / 0.05).exp();
            if self.level_db.abs() < 0.01 {
                self.level_db = 0.0;
            }
            return;
        }
        let Some((want, measured)) = self.wanted(config) else {
            return;
        };
        let want = want.clamp(-MAX_LEVEL_DB, MAX_LEVEL_DB);
        if std::mem::take(&mut self.snap) {
            self.level_db = want;
            return;
        }
        let rate = if measured {
            MEASURED_DB_PER_S
        } else {
            LIVE_DB_PER_S
        };
        let step = rate * dt;
        self.level_db += (want - self.level_db).clamp(-step, step);
    }

    fn check(&mut self, channels: &mut [&mut [f32]], check: MasterCheck) {
        if check == MasterCheck::Off || channels.len() < 2 {
            return;
        }
        let sr = self.sample_rate;
        let (narrow, high_pass, low_pass) = match check {
            MasterCheck::Off => return,
            MasterCheck::Mono => (0.0, None, None),
            MasterCheck::Phone => (0.0, Some(260.0), Some(7_500.0)),
            MasterCheck::Laptop => (0.3, Some(160.0), Some(15_000.0)),
        };
        let hp = high_pass.map(|hz| SvfFilter::coeffs(SvfMode::Highpass, hz, 0.707, 0.0, sr));
        let lp = low_pass.map(|hz| SvfFilter::coeffs(SvfMode::Lowpass, hz, 0.707, 0.0, sr));
        let (left, right) = channels.split_at_mut(1);
        for (l, r) in left[0].iter_mut().zip(right[0].iter_mut()) {
            let mid = (*l + *r) * 0.5;
            let side = (*l - *r) * 0.5 * narrow;
            let mut out = [mid + side, mid - side];
            for (c, v) in out.iter_mut().enumerate() {
                if let Some(hp) = &hp {
                    *v = self.check_filters[c][0].process(*v, hp);
                    *v = self.check_filters[c][1].process(*v, hp);
                }
                if let Some(lp) = &lp {
                    *v = self.check_filters[c][2].process(*v, lp);
                    *v = self.check_filters[c][3].process(*v, lp);
                }
            }
            *l = out[0];
            *r = out[1];
        }
    }
}

/// The ceiling and release as the limiter's own, with the fixed look-ahead.
fn limiter_config(config: &MasterConfig) -> LimiterConfig {
    LimiterConfig {
        ceiling: 10f32.powf(config.ceiling_db / 20.0),
        lookahead_ms: fontelle_types::LIMITER_LOOKAHEAD_MS,
        release_ms: config.release_ms,
    }
}

/// The glue as a compressor: one knob, from a whisper to a firm hold.
fn compressor_config(config: &MasterConfig) -> CompressorConfig {
    let g = (config.glue / 100.0).clamp(0.0, 1.0);
    CompressorConfig {
        threshold_db: -8.0 - 16.0 * g,
        ratio: 1.3 + 2.7 * g,
        attack_ms: config.glue_attack_ms,
        release_ms: config.glue_release_ms,
        knee_db: 8.0,
        makeup_db: 0.0,
        auto_makeup: false,
        detection: DetectionMode::Rms,
        mix: 1.0,
    }
}

fn width_config(config: &MasterConfig) -> WidthConfig {
    WidthConfig {
        width: config.width,
        mono_below_hz: config.mono_below_hz.max(fontelle_types::MASTER_MONO_OFF_HZ),
        mid_db: 0.0,
        side_db: 0.0,
        mix: 1.0,
    }
}

/// Clean and tone as the EQ's eight bands: a steep low cut, a gentle high
/// cut (off at the top of its knob), and the four broad moves.
fn write_eq(eq: &mut EqConfig, config: &MasterConfig) {
    let mut band = |i: usize, band_type: BandType, hz: f32, gain: f32, q: f32, on: bool| {
        let b = &mut eq.bands[i];
        b.band_type = band_type;
        b.freq_hz = hz;
        b.gain_db = gain;
        b.q = q;
        b.enabled = on;
        b.solo = false;
        b.channel = BandChannel::Stereo;
    };
    band(0, BandType::HighPass24, config.low_cut_hz, 0.0, 0.707, true);
    band(
        1,
        BandType::LowPass12,
        config.high_cut_hz,
        0.0,
        0.707,
        config.high_cut_hz < 21_500.0,
    );
    band(
        2,
        BandType::LowShelf,
        90.0,
        config.low_db,
        0.7,
        config.low_db != 0.0,
    );
    band(
        3,
        BandType::Bell,
        300.0,
        config.mud_db,
        0.8,
        config.mud_db != 0.0,
    );
    band(
        4,
        BandType::Bell,
        3_000.0,
        config.presence_db,
        0.8,
        config.presence_db != 0.0,
    );
    band(
        5,
        BandType::HighShelf,
        12_000.0,
        config.air_db,
        0.7,
        config.air_db != 0.0,
    );
    band(6, BandType::Bell, 1_000.0, 0.0, 1.0, false);
    band(7, BandType::Bell, 1_000.0, 0.0, 1.0, false);
    eq.mix = 1.0;
}
