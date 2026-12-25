//! Generic Cell Rate Algorithm (GCRA) smooth per-node RPM pacer.
//!
//! Tracks a single 64-bit Theoretical Arrival Time (`tat_ms`) per upstream account/node so
//! accounts configured with `max_rpm` emit requests evenly across the minute instead of firing
//! a 2x burst across minute boundaries that triggers upstream 429 rate limits.
//!
//! When a node is temporarily paced, [`GcraPacer::next_allowed_at_ms`] returns the exact
//! millisecond at which the next request becomes eligible so the scheduler's
//! `CooldownWakeupHeap` can wake waiting users without polling.

/// Fixed minute window in milliseconds.
const WINDOW_MS: u64 = 60_000;

/// Single-timestamp GCRA pacer (8 bytes per node, zero heap allocations).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcraPacer {
    /// Theoretical Arrival Time (ms) for the next perfectly spaced request.
    tat_ms: u64,
}

impl GcraPacer {
    pub const fn new() -> Self {
        Self { tat_ms: 0 }
    }

    /// Emission interval `T = ceil(60_000 / max_rpm)` in milliseconds.
    #[inline]
    pub const fn emission_interval_ms(max_rpm: u32) -> u64 {
        if max_rpm == 0 {
            return 0;
        }
        let rpm = max_rpm as u64;
        let interval = WINDOW_MS.div_ceil(rpm);
        if interval == 0 { 1 } else { interval }
    }

    /// Default micro-burst allowance for a node with `max_rpm` and `max_concurrency`.
    /// Allows a small natural burst (2..=5, never exceeding `max_rpm`) while preventing
    /// full-window spikes.
    #[inline]
    pub fn default_burst(max_rpm: u32, max_concurrency: u32) -> u32 {
        if max_rpm <= 1 {
            return max_rpm;
        }
        let target = max_concurrency.clamp(2, 5);
        target.min(max_rpm)
    }

    /// Returns `None` if a request at `now_ms` is immediately eligible, or `Some(allow_at_ms)`
    /// indicating the exact millisecond the pacer will next admit a request.
    #[inline]
    pub fn next_allowed_at_ms(&self, now_ms: u64, max_rpm: u32, burst: u32) -> Option<u64> {
        if max_rpm == 0 {
            return None;
        }
        let interval = Self::emission_interval_ms(max_rpm);
        let effective_burst = burst.max(1).min(max_rpm) as u64;
        let tolerance = effective_burst.saturating_sub(1).saturating_mul(interval);
        let allow_at = self.tat_ms.saturating_sub(tolerance);
        if now_ms >= allow_at {
            None
        } else {
            Some(allow_at)
        }
    }

    /// Check and atomically advance `tat_ms` on admission.
    /// Returns `Ok(())` if admitted, or `Err(next_allowed_at_ms)` if paced.
    #[inline]
    pub fn try_admit(&mut self, now_ms: u64, max_rpm: u32, burst: u32) -> Result<(), u64> {
        if let Some(allow_at) = self.next_allowed_at_ms(now_ms, max_rpm, burst) {
            return Err(allow_at);
        }
        self.record_admitted(now_ms, max_rpm);
        Ok(())
    }

    /// Advance `tat_ms` after checks have already succeeded.
    #[inline]
    pub fn record_admitted(&mut self, now_ms: u64, max_rpm: u32) {
        if max_rpm == 0 {
            return;
        }
        let interval = Self::emission_interval_ms(max_rpm);
        self.tat_ms = self.tat_ms.max(now_ms).saturating_add(interval);
    }

    /// Roll back one previously recorded admission when a downstream gate rejects the reservation.
    #[inline]
    pub fn rollback_one(&mut self, max_rpm: u32) {
        if max_rpm == 0 {
            return;
        }
        let interval = Self::emission_interval_ms(max_rpm);
        self.tat_ms = self.tat_ms.saturating_sub(interval);
    }

    #[inline]
    pub const fn tat_ms(&self) -> u64 {
        self.tat_ms
    }
}

#[cfg(test)]
mod tests {
    use super::GcraPacer;

    #[test]
    fn allows_small_burst_then_paces_evenly() {
        let mut pacer = GcraPacer::new();
        // 60 RPM => 1,000 ms interval, burst = 3.
        assert_eq!(pacer.try_admit(10_000, 60, 3), Ok(()));
        assert_eq!(pacer.try_admit(10_000, 60, 3), Ok(()));
        assert_eq!(pacer.try_admit(10_000, 60, 3), Ok(()));
        // 4th request at the same instant is paced until 11_000 ms.
        assert_eq!(pacer.try_admit(10_000, 60, 3), Err(11_000));
        assert_eq!(pacer.try_admit(10_999, 60, 3), Err(11_000));
        assert_eq!(pacer.try_admit(11_000, 60, 3), Ok(()));
        // Next request is paced until 12_000 ms.
        assert_eq!(pacer.try_admit(11_500, 60, 3), Err(12_000));
    }

    #[test]
    fn eliminates_cross_minute_double_burst() {
        let mut pacer = GcraPacer::new();
        // 30 RPM => 2,000 ms interval, burst = 2.
        assert_eq!(pacer.try_admit(59_000, 30, 2), Ok(()));
        assert_eq!(pacer.try_admit(59_000, 30, 2), Ok(()));
        // Even across the 60_000 ms minute boundary, a 3rd instant request must wait until 61_000 ms.
        assert_eq!(pacer.try_admit(60_000, 30, 2), Err(61_000));
        assert_eq!(pacer.try_admit(61_000, 30, 2), Ok(()));
    }

    #[test]
    fn idle_gap_resets_burst_cleanly() {
        let mut pacer = GcraPacer::new();
        assert_eq!(pacer.try_admit(1_000, 60, 2), Ok(()));
        assert_eq!(pacer.try_admit(1_000, 60, 2), Ok(()));
        assert_eq!(pacer.try_admit(1_000, 60, 2), Err(2_000));
        // After a long idle period, a fresh burst of 2 is allowed again.
        assert_eq!(pacer.try_admit(100_000, 60, 2), Ok(()));
        assert_eq!(pacer.try_admit(100_000, 60, 2), Ok(()));
        assert_eq!(pacer.try_admit(100_000, 60, 2), Err(101_000));
    }

    #[test]
    fn rollback_undoes_one_interval() {
        let mut pacer = GcraPacer::new();
        assert_eq!(pacer.try_admit(5_000, 60, 1), Ok(()));
        assert_eq!(pacer.try_admit(5_000, 60, 1), Err(6_000));
        pacer.rollback_one(60);
        assert_eq!(pacer.try_admit(5_000, 60, 1), Ok(()));
    }
}
