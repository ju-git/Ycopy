//! Throughput history shown in the graph under the progress bar.
//!
//! The whole history of a job is kept: when the number of samples exceeds
//! [`MAX_SAMPLES`], neighbouring samples are merged two by two and the sampling
//! interval doubles, so memory stays bounded and the graph always shows the
//! full copy, like the Windows copy dialog.

use std::time::Duration;

/// Maximum number of samples kept (about the width of the graph in pixels).
const MAX_SAMPLES: usize = 540;
/// Initial delay between two samples.
const INITIAL_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub struct RateHistory {
    samples: Vec<f64>,
    interval: Duration,
    last_time: Duration,
    last_bytes: u64,
}

impl Default for RateHistory {
    fn default() -> Self {
        RateHistory { samples: Vec::new(), interval: INITIAL_INTERVAL, last_time: Duration::ZERO, last_bytes: 0 }
    }
}

impl RateHistory {
    pub fn clear(&mut self) {
        *self = RateHistory::default();
    }

    /// Records a progress snapshot (`elapsed` since the start of the job,
    /// `bytes` copied so far). Returns `true` if a new sample was added.
    pub fn record(&mut self, elapsed: Duration, bytes: u64) -> bool {
        if elapsed < self.last_time + self.interval {
            return false;
        }
        let span = (elapsed - self.last_time).as_secs_f64();
        let rate = bytes.saturating_sub(self.last_bytes) as f64 / span;
        self.samples.push(rate);
        self.last_time = elapsed;
        self.last_bytes = bytes;

        if self.samples.len() > MAX_SAMPLES {
            self.samples = self.samples.chunks(2).map(|c| c.iter().sum::<f64>() / c.len() as f64).collect();
            self.interval *= 2;
        }
        true
    }

    pub fn samples(&self) -> &[f64] {
        &self.samples
    }

    /// The most recent sample, in bytes per second.
    pub fn current(&self) -> f64 {
        self.samples.last().copied().unwrap_or(0.0)
    }

    /// Top of the vertical axis: the highest sample plus some headroom.
    pub fn scale_max(&self) -> f64 {
        let peak = self.samples.iter().copied().fold(0.0, f64::max);
        (peak * 1.15).max(1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_are_spaced_by_the_interval() {
        let mut h = RateHistory::default();
        assert!(!h.record(Duration::from_millis(100), 1000));
        assert!(h.record(Duration::from_millis(250), 2500));
        assert_eq!(h.samples(), &[10_000.0]);
        assert!(h.record(Duration::from_millis(500), 5000));
        assert_eq!(h.samples().len(), 2);
    }

    #[test]
    fn history_is_compacted_when_full() {
        let mut h = RateHistory::default();
        let mut t = Duration::ZERO;
        let mut bytes = 0;
        for _ in 0..2000 {
            t += h.interval;
            bytes += 1000;
            h.record(t, bytes);
        }
        assert!(h.samples().len() <= MAX_SAMPLES);
    }
}
