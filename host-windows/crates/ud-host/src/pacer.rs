//! Frame pacer: caps capture → encode at the virtual monitor's refresh rate.
//!
//! DXGI Desktop Duplication reports every pointer move, so a fast mouse yields ~200 updates/s
//! while the tablet panel shows at most its refresh rate (120 Hz). Frames above that rate are
//! never displayed but cost encoder time and USB bandwidth. The pacer waits until the next
//! frame slot *before* acquiring: DXGI accumulates the updates in between, so the frame taken
//! at the slot is the newest image and nothing is lost, only coalesced.
//!
//! Waiting is a hybrid sleep: `thread::sleep` (a high-resolution waitable timer in Rust's std on
//! Windows) for all but the last [`SPIN_MARGIN`], then a yielding spin for µs precision.

use std::time::{Duration, Instant};

/// Final part of each wait that is spun instead of slept (timer wake-up jitter).
const SPIN_MARGIN: Duration = Duration::from_micros(1500);

pub struct FramePacer {
    interval: Duration,
    /// Start of the next frame slot; `None` until the first frame.
    next: Option<Instant>,
}

impl FramePacer {
    /// `fps` = target rate (refresh rate of the active mode); 0 disables pacing.
    pub fn new(fps: u32) -> Self {
        let interval = if fps == 0 { Duration::ZERO } else { Duration::from_micros(1_000_000 / fps as u64) };
        Self { interval, next: None }
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// How long to wait at `now` before the next frame may be taken.
    pub fn remaining(&self, now: Instant) -> Duration {
        self.next.map_or(Duration::ZERO, |n| n.saturating_duration_since(now))
    }

    /// Blocks until the next frame slot.
    pub fn wait(&self) {
        loop {
            let left = self.remaining(Instant::now());
            if left.is_zero() {
                return;
            }
            if left > SPIN_MARGIN {
                std::thread::sleep(left - SPIN_MARGIN);
            } else {
                std::thread::yield_now();
            }
        }
    }

    /// Records that a frame was taken at `now` and schedules the next slot. Slots follow a fixed
    /// grid (no drift from wake-up jitter); after an idle gap the grid restarts at `now`.
    pub fn frame_taken(&mut self, now: Instant) {
        let next = match self.next {
            Some(slot) if now < slot + self.interval => slot + self.interval,
            _ => now + self.interval,
        };
        self.next = Some(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_from_fps() {
        assert_eq!(FramePacer::new(120).interval(), Duration::from_micros(8333));
        assert_eq!(FramePacer::new(60).interval(), Duration::from_micros(16666));
        assert_eq!(FramePacer::new(0).interval(), Duration::ZERO);
    }

    #[test]
    fn first_frame_is_immediate_then_one_interval() {
        let mut p = FramePacer::new(100);
        let t = Instant::now();
        assert_eq!(p.remaining(t), Duration::ZERO);
        p.frame_taken(t);
        assert_eq!(p.remaining(t), Duration::from_millis(10));
        assert_eq!(p.remaining(t + Duration::from_millis(4)), Duration::from_millis(6));
        assert_eq!(p.remaining(t + Duration::from_millis(12)), Duration::ZERO);
    }

    #[test]
    fn grid_does_not_drift_with_late_wakeups() {
        let mut p = FramePacer::new(100);
        let t = Instant::now();
        p.frame_taken(t);
        // Woke 1 ms late: the next slot stays on the 10 ms grid.
        p.frame_taken(t + Duration::from_millis(11));
        assert_eq!(p.remaining(t + Duration::from_millis(11)), Duration::from_millis(9));
    }

    #[test]
    fn idle_gap_restarts_grid() {
        let mut p = FramePacer::new(100);
        let t = Instant::now();
        p.frame_taken(t);
        let later = t + Duration::from_millis(500);
        p.frame_taken(later);
        assert_eq!(p.remaining(later), Duration::from_millis(10));
    }

    #[test]
    fn caps_rate_in_real_time() {
        let mut p = FramePacer::new(200);
        let start = Instant::now();
        for _ in 0..21 {
            p.wait();
            p.frame_taken(Instant::now());
        }
        // 20 intervals of 5 ms; the hybrid sleep keeps us close above that.
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(100), "{took:?}");
        assert!(took < Duration::from_millis(160), "{took:?}");
    }
}
