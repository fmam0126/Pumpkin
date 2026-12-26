//! Local, bounded counters for the PS3 console. Only completed work enters a sample.

use std::{
    fmt, mem,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_secs(5);
// Leave room for catch-up ticks. Never grow the sample indefinitely during a sprint.
const MAX_TICK_SAMPLES: usize = 256;
static WINDOW: Mutex<Option<Window>> = Mutex::new(None);

#[derive(Default)]
pub struct Timing {
    pub count: u32,
    pub elapsed: Duration,
}

impl Timing {
    pub fn record(&mut self, elapsed: Duration) {
        self.count += 1;
        self.elapsed += elapsed;
    }
}

impl fmt::Display for Timing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ms = self.elapsed.as_secs_f64() * 1000.0;
        write!(f, "{}/{ms:.1}", self.count)
    }
}

#[derive(Default)]
pub struct PlacementProbe {
    pub calls: u32,
    pub timed: Timing,
}

impl PlacementProbe {
    pub fn start(&mut self) -> Option<(&mut Timing, Instant)> {
        // A prime interval avoids consistently sampling the same Y in every column.
        const STRIDE: u32 = 127;
        self.calls += 1;
        self.calls
            .is_multiple_of(STRIDE)
            .then(|| (&mut self.timed, Instant::now()))
    }

    fn merge(&mut self, other: &Self) {
        self.calls += other.calls;
        self.timed.count += other.timed.count;
        self.timed.elapsed += other.timed.elapsed;
    }
}

#[derive(Default)]
pub struct PlacementProfile {
    pub solid: PlacementProbe,
    pub aquifer: PlacementProbe,
    pub writes: PlacementProbe,
}

impl PlacementProfile {
    pub fn merge(&mut self, other: &Self) {
        self.solid.merge(&other.solid);
        self.aquifer.merge(&other.aquifer);
        self.writes.merge(&other.writes);
    }
}

#[derive(Default)]
pub struct Generation {
    pub total: Timing,
    pub queue: Timing,
    pub structures: Timing,
    pub biomes: Timing,
    pub noise: Timing,
    pub surface: Timing,
    pub carvers: Timing,
    pub features: Timing,
    pub lighting: Timing,
    pub other: Timing,
    // Nested timings. Interpolation is part of density and vein sampling.
    pub density: Timing,
    pub veins: Timing,
    pub interpolation: Timing,
    pub placement: Timing,
    pub placement_profile: PlacementProfile,
}

#[derive(Clone, Copy, Default)]
pub struct Retention {
    pub holders: usize,
    pub published: usize,
    pub unloading: usize,
}

#[derive(Default)]
pub struct Storage {
    pub retained: Retention,
    pub save: Timing,
    pub staged: usize,
    pub flush: Timing,
}

#[derive(Default)]
pub struct WorldTiming {
    pub poi: Duration,
    pub packets: Duration,
    pub activation: Duration,
    pub environment: Duration,
    pub lighting: Duration,
    pub chunks: Duration,
    pub players: Duration,
    pub entities: Duration,
    pub tracking: Duration,
    pub block_entities: Duration,
    pub notify: Duration,
}

#[derive(Default)]
pub struct Sample {
    pub elapsed: Duration,
    pub ticks: u32,
    tick_time: Duration,
    pub max_tick: Duration,
    pub peak_world: WorldTiming,
    pub over_50_ms: u32,
    pub over_100_ms: u32,
    pub tick_us: Vec<u32>,
    pub generation: Generation,
    pub storage: Storage,
    pub chunks: usize,
    pub encoding_time: Duration,
}

impl Sample {
    #[must_use]
    pub fn tps(&self) -> f64 {
        f64::from(self.ticks) / self.elapsed.as_secs_f64()
    }

    #[must_use]
    pub const fn avg_tick(&self) -> Option<Duration> {
        self.tick_time.checked_div(self.ticks)
    }

    /// Nearest-rank percentiles, omitted when the window could not hold every tick.
    pub fn percentiles(&mut self) -> Option<(u32, u32)> {
        let n = self.tick_us.len();
        if n == 0 || n != self.ticks as usize {
            return None;
        }
        self.tick_us.sort_unstable();
        let at = |rank: usize| self.tick_us[(n * rank).div_ceil(100) - 1];
        Some((at(95), at(99)))
    }

    fn tick(&mut self, duration: Duration, world: WorldTiming) {
        self.ticks += 1;
        self.tick_time += duration;
        self.over_50_ms += u32::from(duration > Duration::from_millis(50));
        self.over_100_ms += u32::from(duration > Duration::from_millis(100));
        if self.tick_us.len() < MAX_TICK_SAMPLES {
            self.tick_us
                .push(u32::try_from(duration.as_micros()).unwrap_or(u32::MAX));
        }
        if duration > self.max_tick {
            self.max_tick = duration;
            self.peak_world = world;
        }
    }
}

struct Window {
    since: Instant,
    sample: Sample,
    // The console can rotate the window between world completion and record_tick.
    pending: WorldTiming,
}

impl Window {
    fn tick(&mut self, duration: Duration) {
        self.sample.tick(duration, mem::take(&mut self.pending));
    }

    fn take(&mut self, now: Instant) -> Option<Sample> {
        let elapsed = now.duration_since(self.since);
        if elapsed < INTERVAL {
            return None;
        }
        self.since = now;
        let mut sample = mem::replace(&mut self.sample, new_sample());
        // The scheduler sleeps when nothing changes. Keep its last snapshot
        // while resetting the actual work done during this interval.
        self.sample.storage.retained = sample.storage.retained;
        sample.elapsed = elapsed;
        Some(sample)
    }
}

fn new_sample() -> Sample {
    Sample {
        tick_us: Vec::with_capacity(MAX_TICK_SAMPLES),
        ..Sample::default()
    }
}

fn window() -> MutexGuard<'static, Option<Window>> {
    WINDOW.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn start(since: Instant) {
    *window() = Some(Window {
        since,
        sample: new_sample(),
        pending: WorldTiming::default(),
    });
}

// The PS3 port runs a single overworld on its simulation worker.
pub fn record_world(timing: WorldTiming) {
    if let Some(window) = window().as_mut() {
        window.pending = timing;
    }
}

pub fn record_tick(duration: Duration) {
    if let Some(window) = window().as_mut() {
        window.tick(duration);
    }
}

pub fn record_generation(update: impl FnOnce(&mut Generation)) {
    if let Some(window) = window().as_mut() {
        update(&mut window.sample.generation);
    }
}

pub fn record_storage(update: impl FnOnce(&mut Storage)) {
    if let Some(window) = window().as_mut() {
        update(&mut window.sample.storage);
    }
}

pub fn record_encoding(chunks: usize, duration: Duration) {
    if let Some(window) = window().as_mut() {
        window.sample.chunks += chunks;
        window.sample.encoding_time += duration;
    }
}

#[must_use]
pub fn take_sample() -> Option<Sample> {
    window().as_mut()?.take(Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_follows_the_completed_tick_across_sample_boundaries() {
        let start = Instant::now();
        let mut window = Window {
            since: start,
            sample: new_sample(),
            pending: WorldTiming::default(),
        };
        window.tick(Duration::from_millis(20));
        window.pending.players = Duration::from_millis(40);
        let first = window.take(start + INTERVAL).unwrap();
        assert_eq!(first.peak_world.players, Duration::ZERO);
        for ms in (1..=100).rev() {
            window.tick(Duration::from_millis(ms));
        }
        let mut second = window.take(start + INTERVAL * 2).unwrap();
        assert_eq!(second.peak_world.players, Duration::from_millis(40));
        assert_eq!(second.percentiles(), Some((95_000, 99_000)));
        assert_eq!((second.over_50_ms, second.over_100_ms), (50, 0));
        for _ in 0..=MAX_TICK_SAMPLES {
            window.tick(Duration::from_millis(101));
        }
        let mut sprint = window.take(start + INTERVAL * 3).unwrap();
        assert_eq!(sprint.percentiles(), None);
        assert_eq!(sprint.over_100_ms, sprint.ticks);
        assert_eq!(sprint.peak_world.players, Duration::ZERO);
    }

    #[test]
    fn late_poll_uses_wall_time_and_resets_the_entire_window() {
        let start = Instant::now();
        let mut window = Window {
            since: start,
            sample: Sample::default(),
            pending: WorldTiming::default(),
        };
        window.tick(Duration::from_millis(80));
        assert!(window.take(start + Duration::from_secs(4)).is_none());
        window.tick(Duration::from_millis(10));
        window.tick(Duration::from_millis(30));
        window.sample.storage.retained.holders = 17;
        window.sample.storage.staged = 3;
        window.sample.storage.flush.record(Duration::from_millis(5));
        let sample = window.take(start + Duration::from_secs(6)).unwrap();
        assert_eq!(sample.storage.staged, 3);
        assert_eq!(sample.tps(), 0.5);
        assert_eq!(sample.avg_tick(), Some(Duration::from_millis(40)));
        assert_eq!(sample.max_tick, Duration::from_millis(80));

        let stalled = window.take(start + Duration::from_secs(11)).unwrap();
        assert_eq!(stalled.tps(), 0.0);
        assert_eq!(stalled.avg_tick(), None);
        assert_eq!(stalled.max_tick, Duration::ZERO);
        assert_eq!(stalled.storage.retained.holders, 17);
        assert_eq!(stalled.storage.staged, 0);
        assert_eq!(stalled.storage.flush.count, 0);
    }
}
