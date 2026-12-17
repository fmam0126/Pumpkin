//! Local, bounded counters for the PS3 console. Only completed work enters a sample.

use std::{
    mem,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_secs(5);
static WINDOW: Mutex<Option<Window>> = Mutex::new(None);

#[derive(Default)]
pub struct Sample {
    pub elapsed: Duration,
    pub ticks: u32,
    tick_time: Duration,
    pub max_tick: Duration,
    pub stages: u32,
    pub generation_time: Duration,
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

    fn tick(&mut self, duration: Duration) {
        self.ticks += 1;
        self.tick_time += duration;
        self.max_tick = self.max_tick.max(duration);
    }
}

struct Window {
    since: Instant,
    sample: Sample,
}

impl Window {
    fn take(&mut self, now: Instant) -> Option<Sample> {
        let elapsed = now.duration_since(self.since);
        if elapsed < INTERVAL {
            return None;
        }
        self.since = now;
        let mut sample = mem::take(&mut self.sample);
        sample.elapsed = elapsed;
        Some(sample)
    }
}

fn window() -> MutexGuard<'static, Option<Window>> {
    WINDOW.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn start(since: Instant) {
    *window() = Some(Window {
        since,
        sample: Sample::default(),
    });
}

pub fn record_tick(duration: Duration) {
    if let Some(window) = window().as_mut() {
        window.sample.tick(duration);
    }
}

pub fn record_generation(duration: Duration) {
    if let Some(window) = window().as_mut() {
        window.sample.stages += 1;
        window.sample.generation_time += duration;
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
    fn late_poll_uses_wall_time_and_resets_the_entire_window() {
        let start = Instant::now();
        let mut window = Window {
            since: start,
            sample: Sample::default(),
        };
        window.sample.tick(Duration::from_millis(80));
        assert!(window.take(start + Duration::from_secs(4)).is_none());
        window.sample.tick(Duration::from_millis(10));
        window.sample.tick(Duration::from_millis(30));
        let sample = window.take(start + Duration::from_secs(6)).unwrap();
        assert_eq!(sample.tps(), 0.5);
        assert_eq!(sample.avg_tick(), Some(Duration::from_millis(40)));
        assert_eq!(sample.max_tick, Duration::from_millis(80));

        let stalled = window.take(start + Duration::from_secs(11)).unwrap();
        assert_eq!(stalled.tps(), 0.0);
        assert_eq!(stalled.avg_tick(), None);
        assert_eq!(stalled.max_tick, Duration::ZERO);
    }
}
