//! Presence send rate pacer.
//!
//! Mirrors Kizzy-Enhanced's `RpcPacer`: enforces a minimum interval between
//! presence sends and a maximum idle interval so stale sessions are refreshed
//! periodically without flooding Discord.

use std::time::Instant;

/// Paces presence updates per instance.
///
/// - `min_interval_ms`: minimum milliseconds between meaningful sends.
/// - `max_idle_interval_ms`: maximum milliseconds before an idle refresh is forced.
/// - `debug_tag`: instance label used in debug logs.
pub struct RpcPacer {
    min_interval_ms: u64,
    max_idle_interval_ms: u64,
    debug_tag: String,
    last_send_time: Option<Instant>,
    last_force_time: Option<Instant>,
}

impl RpcPacer {
    /// Creates a new pacer with the given intervals.
    pub fn new(min_interval_ms: u64, max_idle_interval_ms: u64, debug_tag: impl Into<String>) -> Self {
        Self {
            min_interval_ms,
            max_idle_interval_ms,
            debug_tag: debug_tag.into(),
            last_send_time: None,
            last_force_time: None,
        }
    }

    /// Resets the pacer state (used on restart / rebind).
    pub fn reset(&mut self) {
        self.last_send_time = None;
        self.last_force_time = None;
    }

    /// Attempts to acquire a send slot.
    ///
    /// Returns `true` when the caller may send presence now.
    ///
    /// - `has_meaningful_change`: whether the payload differs from the last sent one.
    /// - `force_refresh`: whether the caller explicitly requests a forced send.
    pub fn acquire_send_slot(
        &mut self,
        has_meaningful_change: bool,
        force_refresh: bool,
    ) -> bool {
        let now = Instant::now();

        // A forced refresh always grants a slot (respecting cooldown below).
        if force_refresh {
            if let Some(last) = self.last_force_time {
                if now.duration_since(last).as_millis() < self.min_interval_ms as u128 {
                    return false;
                }
            }
            self.last_force_time = Some(now);
            self.last_send_time = Some(now);
            return true;
        }

        // Idle refresh: grant a slot after max_idle_interval_ms even without change.
        if let Some(last) = self.last_send_time {
            let idle_elapsed = now.duration_since(last).as_millis();
            if idle_elapsed >= self.max_idle_interval_ms as u128 {
                self.last_send_time = Some(now);
                return true;
            }
        } else {
            // First send is always allowed.
            self.last_send_time = Some(now);
            return true;
        }

        // No meaningful change and not within idle window: suppress the send.
        if !has_meaningful_change {
            return false;
        }

        // Meaningful change: respect the min interval.
        if let Some(last) = self.last_send_time {
            if now.duration_since(last).as_millis() < self.min_interval_ms as u128 {
                return false;
            }
        }

        self.last_send_time = Some(now);
        true
    }
}

impl Default for RpcPacer {
    fn default() -> Self {
        Self::new(500, 14_500, "rpc")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn first_send_is_always_allowed() {
        let mut pacer = RpcPacer::new(500, 14_500, "test");
        assert!(pacer.acquire_send_slot(false, false));
    }

    #[test]
    fn suppresses_duplicate_sends_within_min_interval() {
        let mut pacer = RpcPacer::new(500, 14_500, "test");
        assert!(pacer.acquire_send_slot(false, false));
        assert!(!pacer.acquire_send_slot(false, false));
    }

    #[test]
    fn forced_refresh_grants_slot() {
        let mut pacer = RpcPacer::new(500, 14_500, "test");
        assert!(pacer.acquire_send_slot(false, false));
        assert!(!pacer.acquire_send_slot(false, false));
        assert!(pacer.acquire_send_slot(false, true));
    }

    #[test]
    fn idle_refresh_after_max_interval() {
        let mut pacer = RpcPacer::new(500, 100, "test");
        assert!(pacer.acquire_send_slot(false, false));
        assert!(!pacer.acquire_send_slot(false, false));
        // Force time forward by waiting past the idle interval (small interval for test).
        std::thread::sleep(Duration::from_millis(150));
        assert!(pacer.acquire_send_slot(false, false));
    }
}
