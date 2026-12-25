use crate::state::ConnectionStatus;
use rand::{Rng, SeedableRng, rngs::StdRng};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisconnectReason {
    TransientNetwork, ServerClose, AuthRevoked, TlsError, UpdateRequired, ManualDisconnect, EndpointGone,
}

impl DisconnectReason {
    pub(crate) fn terminal_status(self) -> ConnectionStatus {
        match self {
            Self::AuthRevoked => ConnectionStatus::AuthRevoked,
            Self::UpdateRequired => ConnectionStatus::UpdateRequired,
            Self::EndpointGone => ConnectionStatus::RepairRequired { message: "endpoint_gone".into() },
            _ => ConnectionStatus::Disconnected,
        }
    }
}

pub fn should_retry(reason: DisconnectReason) -> bool {
    matches!(reason, DisconnectReason::TransientNetwork | DisconnectReason::ServerClose | DisconnectReason::TlsError)
}

pub struct BackoffPolicy { attempt: u32, rng: StdRng }

impl std::fmt::Debug for BackoffPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackoffPolicy")
            .field("attempt", &self.attempt)
            .field_with("rng", |f| f.write_str("<StdRng>"))
            .finish()
    }
}

impl Default for BackoffPolicy {
    fn default() -> Self { Self { attempt: 0, rng: StdRng::from_entropy() } }
}

impl BackoffPolicy {
    pub fn seeded(seed: u64) -> Self { Self { attempt: 0, rng: StdRng::seed_from_u64(seed) } }
    pub fn attempt(&self) -> u32 { self.attempt }
    pub fn reset(&mut self) { self.attempt = 0; }
    #[optimize(speed)]
    pub(crate) fn next_delay_for(&mut self, reason: DisconnectReason) -> u64 {
        if reason == DisconnectReason::TlsError {
            let delay = 30_000 << self.attempt.min(2);
            self.attempt = self.attempt.saturating_add(1);
            delay
        } else {
            self.next_delay_ms()
        }
    }
    #[optimize(speed)]
    pub(crate) fn next_delay_for_mode(&mut self, reason: DisconnectReason, background: bool) -> u64 {
        if !background {
            return self.next_delay_for(reason);
        }
        if reason == DisconnectReason::TlsError {
            let delay = (60_000_u64 << self.attempt.min(4)).min(900_000);
            self.attempt = self.attempt.saturating_add(1);
            delay
        } else {
            let ceiling = (5_000_u64 << self.attempt.min(8)).min(900_000);
            self.attempt = self.attempt.saturating_add(1);
            self.rng.gen_range((ceiling / 2)..=ceiling)
        }
    }
    #[optimize(speed)]
    pub fn next_delay_ms(&mut self) -> u64 {
        let ceiling = (1000_u64 << self.attempt.min(5)).min(30_000);
        self.attempt = self.attempt.saturating_add(1);
        self.rng.gen_range(0..=ceiling)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tls_retries_slowly_and_resets_on_recovery() {
        let mut policy = BackoffPolicy::seeded(5);
        assert!(should_retry(DisconnectReason::TlsError));
        for delay in [30_000, 60_000, 120_000, 120_000] {
            assert_eq!(policy.next_delay_for(DisconnectReason::TlsError), delay);
        }
        assert_eq!(format!("{policy:?}"), "BackoffPolicy { attempt: 4, rng: <StdRng> }");
        policy.reset();
        assert_eq!(policy.next_delay_for(DisconnectReason::TlsError), 30_000);
        assert_eq!(DisconnectReason::EndpointGone.terminal_status(), ConnectionStatus::RepairRequired { message: "endpoint_gone".into() });
    }

    #[test]
    fn background_backoff_scales_to_fifteen_minutes_and_resets() {
        let mut policy = BackoffPolicy::seeded(7);
        for expected in [60_000, 120_000, 240_000, 480_000, 900_000, 900_000] {
            assert_eq!(policy.next_delay_for_mode(DisconnectReason::TlsError, true), expected);
        }
        policy.reset();
        assert_eq!(policy.next_delay_for_mode(DisconnectReason::TlsError, true), 60_000);

        policy.reset();
        let mut last = 0;
        for step in 0..10u32 {
            let ceiling = (5_000_u64 << step.min(8)).min(900_000);
            let delay = policy.next_delay_for_mode(DisconnectReason::TransientNetwork, true);
            assert!(((ceiling / 2)..=ceiling).contains(&delay), "step {step}: {delay} not in {}..={ceiling}", ceiling / 2);
            last = delay;
        }
        assert!((450_000..=900_000).contains(&last));
        policy.reset();
        let after_reset = policy.next_delay_for_mode(DisconnectReason::TransientNetwork, true);
        assert!((2_500..=5_000).contains(&after_reset));
    }
}
