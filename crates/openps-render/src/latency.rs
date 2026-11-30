//! Bounded client-side timing samples and presentation deadlines.

use std::collections::VecDeque;

const SAMPLES: usize = 240;

#[derive(Default)]
pub struct Samples(VecDeque<f64>);

impl Samples {
    pub fn push(&mut self, value: f64) {
        if value.is_finite() && value >= 0.0 {
            if self.0.len() == SAMPLES {
                self.0.pop_front();
            }
            self.0.push_back(value);
        }
    }

    pub fn percentiles(&self) -> [f64; 3] {
        let mut values: Vec<_> = self.0.iter().copied().collect();
        if values.is_empty() {
            return [0.0; 3];
        }
        values.sort_by(f64::total_cmp);
        [0.50, 0.95, 0.99].map(|q| values[(q * values.len() as f64).ceil() as usize - 1])
    }

    /// CPU encoding and GPU execution only: never include drawable or presentation waits.
    pub fn render_lead(cpu: &Self, gpu: &Self, interval: f64) -> f64 {
        let maximum = if interval.is_finite() { interval.clamp(0.0005, 0.020) } else { 0.020 };
        (cpu.percentiles()[1] + gpu.percentiles()[1] + 0.0005).clamp(0.0005, maximum)
    }
}

#[derive(Default)]
pub struct DisplaySchedule {
    next: Option<f64>,
    interval: f64,
    pub missed: u64,
}

impl DisplaySchedule {
    /// Accept at most one frame per slot. A late caller skips overdue slots rather than repaying them.
    pub fn due(&mut self, at: f64, hz: f64) -> bool {
        let interval = 1.0 / hz.clamp(1.0, 1000.0);
        if (interval - self.interval).abs() > 0.00001 {
            self.next = None;
            self.interval = interval;
        }
        let next = self.next.get_or_insert(at);
        if at + 0.00001 < *next {
            return false;
        }
        let skipped = ((at - *next).max(0.0) / interval).floor() as u64;
        self.missed += skipped;
        *next += (skipped + 1) as f64 * interval;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_are_bounded_and_ignore_invalid_times() {
        let mut s = Samples::default();
        for n in 1..=240 {
            s.push(n as f64);
        }
        s.push(f64::NAN);
        s.push(-1.0);
        assert_eq!(s.percentiles(), [120.0, 228.0, 238.0]);
        s.push(241.0);
        assert_eq!(s.percentiles(), [121.0, 229.0, 239.0]);
    }

    #[test]
    fn late_slots_are_skipped_not_replayed() {
        let mut s = DisplaySchedule::default();
        assert!(s.due(0.0, 60.0));
        assert!(s.due(0.1, 60.0));
        assert!(!s.due(0.1, 60.0));
        assert_eq!(s.missed, 5);
    }

    #[test]
    fn fixed_refresh_cadence_uses_whole_slots_without_drift() {
        for refresh in [60, 120, 144] {
            let mut s = DisplaySchedule::default();
            let count = (0..refresh * 10).filter(|n| s.due(f64::from(*n) / f64::from(refresh), 60.0)).count();
            assert_eq!(count, 600, "{refresh}");
        }
    }

    #[test]
    fn render_lead_is_measured_but_bounded() {
        let (mut cpu, mut gpu) = (Samples::default(), Samples::default());
        cpu.push(0.001);
        gpu.push(0.002);
        assert!((Samples::render_lead(&cpu, &gpu, 1.0 / 60.0) - 0.0035).abs() < 1e-9);
        gpu.push(1.0);
        assert_eq!(Samples::render_lead(&cpu, &gpu, 0.010), 0.010);
    }
}
