//! Adaptive bitrate: one controller per shared stream, fed by the
//! worst viewer's `ClientStats`. Step-down on loss/latency, cautious
//! step-up on sustained clean reports (pattern: tether abr policy —
//! aggressive down, patient up, cooldown to damp oscillation).

/// One periodic report from a viewer (`Msg::ClientStats`).
#[derive(Debug, Clone, Copy)]
pub struct Report {
    pub rtt_ms: f32,
    /// Permille of video shards lost in the window.
    pub loss_permille: u16,
    pub decode_ms: f32,
    /// Received datagram bitrate the client measured.
    pub bitrate_kbps: u32,
    /// Measured capture→decode latency; informational — ABR keys on
    /// rtt + loss, which lead it.
    pub latency_ms: f32,
}

/// Loss/latency thresholds (permille / ms).
const LOSS_DROP_HARD: u16 = 50;
const LOSS_DROP: u16 = 15;
const RTT_DROP_HARD: f32 = 200.0;
const RTT_DROP: f32 = 120.0;
/// Clean reports needed before stepping up again.
const CLEAN_TO_STEP_UP: u32 = 4;
/// Reports suppressed after each change (oscillation damper).
const COOLDOWN_REPORTS: u32 = 3;
/// Ignore adjustments below this delta — avoid churn for ±2%.
const MIN_DELTA_PCT: f64 = 0.10;

pub struct AbrController {
    current: u64,
    max: u64,
    min: u64,
    clean: u32,
    cooldown: u32,
}

impl AbrController {
    pub fn new(initial_bps: u64, min_bps: u64, max_bps: u64) -> Self {
        Self {
            current: initial_bps.clamp(min_bps, max_bps),
            max: max_bps,
            min: min_bps,
            clean: 0,
            cooldown: 0,
        }
    }

    pub fn current(&self) -> u64 {
        self.current
    }

    /// Feed the worst viewer's report; `Some(new_bps)` when the target
    /// changed meaningfully. `None` reports keep the controller idle
    /// (no viewers / stats not flowing yet).
    pub fn update(&mut self, worst: Report) -> Option<u64> {
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return None;
        }
        let hard = worst.loss_permille > LOSS_DROP_HARD || worst.rtt_ms > RTT_DROP_HARD;
        let soft = worst.loss_permille > LOSS_DROP || worst.rtt_ms > RTT_DROP;
        let target = if hard {
            self.clean = 0;
            (self.current as f64 * 0.6) as u64
        } else if soft {
            self.clean = 0;
            (self.current as f64 * 0.8) as u64
        } else {
            self.clean += 1;
            if self.clean < CLEAN_TO_STEP_UP {
                return None;
            }
            self.clean = 0;
            (self.current as f64 * 1.1) as u64
        };
        self.apply(target)
    }

    /// Immediate multiplicative cut for host-observed congestion —
    /// the congestion controller already cut the send window, so the
    /// next frame should be smaller rather than waiting for the next
    /// stats window (Parsec-style: bitrate as a congestion lever).
    pub fn kick_down(&mut self, factor: f64) -> Option<u64> {
        self.clean = 0;
        self.apply((self.current as f64 * factor) as u64)
    }

    fn apply(&mut self, target: u64) -> Option<u64> {
        let t = target.clamp(self.min, self.max);
        let delta = (t as f64 - self.current as f64).abs() / self.current as f64;
        if delta < MIN_DELTA_PCT {
            return None;
        }
        self.current = t;
        self.cooldown = COOLDOWN_REPORTS;
        Some(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean() -> Report {
        Report {
            rtt_ms: 20.0,
            loss_permille: 0,
            decode_ms: 4.0,
            bitrate_kbps: 8_000,
            latency_ms: 30.0,
        }
    }

    fn lossy(permille: u16) -> Report {
        Report {
            loss_permille: permille,
            ..clean()
        }
    }

    #[test]
    fn loss_steps_down_once_then_cools() {
        let mut c = AbrController::new(8_000_000, 500_000, 20_000_000);
        let t = c.update(lossy(30)).unwrap();
        assert_eq!(t, 6_400_000);
        // Cooldown: no further change for the next reports.
        assert!(c.update(lossy(30)).is_none());
        assert!(c.update(lossy(30)).is_none());
        assert!(c.update(lossy(30)).is_none());
        // After cooldown the persistent loss steps down again.
        let t = c.update(lossy(30)).unwrap();
        assert_eq!(t, 5_120_000);
    }

    #[test]
    fn hard_loss_steps_down_faster() {
        let mut c = AbrController::new(8_000_000, 500_000, 20_000_000);
        assert_eq!(c.update(lossy(80)).unwrap(), 4_800_000);
    }

    #[test]
    fn rtt_spike_steps_down() {
        let mut c = AbrController::new(8_000_000, 500_000, 20_000_000);
        let r = Report {
            rtt_ms: 150.0,
            ..clean()
        };
        assert_eq!(c.update(r).unwrap(), 6_400_000);
    }

    #[test]
    fn clean_reports_step_up_patiently() {
        let mut c = AbrController::new(1_000_000, 500_000, 20_000_000);
        for _ in 0..CLEAN_TO_STEP_UP - 1 {
            assert!(c.update(clean()).is_none());
        }
        // Report #8 steps up (and the cooldown applies to the change).
        let t = c.update(clean()).unwrap();
        assert_eq!(t, 1_100_000);
        // 3 cooldown reports + 7 clean → still quiet; the 11th report
        // post-change steps up again.
        for _ in 0..COOLDOWN_REPORTS + CLEAN_TO_STEP_UP - 1 {
            assert!(c.update(clean()).is_none());
        }
        let t = c.update(clean()).unwrap();
        assert_eq!(t, 1_210_000);
    }

    #[test]
    fn kick_down_cuts_immediately() {
        let mut c = AbrController::new(8_000_000, 500_000, 20_000_000);
        assert_eq!(c.kick_down(0.85), Some(6_800_000));
        assert_eq!(c.current(), 6_800_000);
        // A clean report doesn't undo the cut right away (cooldown).
        assert!(c.update(clean()).is_none());
        // At the floor the kick is a no-op.
        let mut c = AbrController::new(500_000, 500_000, 20_000_000);
        assert_eq!(c.kick_down(0.85), None);
    }

    #[test]
    fn floor_and_cap_hold() {
        let mut c = AbrController::new(600_000, 500_000, 20_000_000);
        // 600k * 0.6 = 360k → clamped to 500k floor (17% < 10%? no —
        // 100k/600k = 17% so it does apply).
        let t = c.update(lossy(90)).unwrap();
        assert_eq!(t, 500_000);
        // At the floor further drops are no-ops.
        for _ in 0..COOLDOWN_REPORTS {
            assert!(c.update(lossy(90)).is_none());
        }
        assert!(c.update(lossy(90)).is_none());
        assert_eq!(c.current(), 500_000);
    }
}
