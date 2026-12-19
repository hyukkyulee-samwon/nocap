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

impl Default for BackoffPolicy {
    fn default() -> Self { Self { attempt: 0, rng: StdRng::from_entropy() } }
}

impl BackoffPolicy {
    pub fn seeded(seed: u64) -> Self { Self { attempt: 0, rng: StdRng::seed_from_u64(seed) } }
    pub fn attempt(&self) -> u32 { self.attempt }
    pub fn reset(&mut self) { self.attempt = 0; }
    pub(crate) fn next_delay_for(&mut self, reason: DisconnectReason) -> u64 {
        if reason == DisconnectReason::TlsError {
            let delay = 30_000 << self.attempt.min(2);
            self.attempt = self.attempt.saturating_add(1);
            delay
        } else {
            self.next_delay_ms()
        }
    }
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
        policy.reset();
        assert_eq!(policy.next_delay_for(DisconnectReason::TlsError), 30_000);
        assert_eq!(DisconnectReason::EndpointGone.terminal_status(), ConnectionStatus::RepairRequired { message: "endpoint_gone".into() });
    }
}
