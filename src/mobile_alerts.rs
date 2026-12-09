//! Ephemeral alerts for paired devices. The history and broadcast share a publication lock
//! so subscribers observe exactly the same sequence order as bootstrap readers.
use chat_protocol::{
    AlertCursor, HarnessEventPayload, HarnessThreadSummary, MobileAlert, MobileAlertCategory,
    MobileAlertTarget, Provider,
};
use chrono::Utc;
use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use uuid::Uuid;

const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
pub const HISTORY_LIMIT: usize = 512;

/// Account labels can default to an email address. Preserve the rest of the label.
pub fn public_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some((before, after)) = rest.split_once('@') {
        let local = if let Some(quoted_start) = before.strip_suffix('"').and_then(|s| s.rfind('"')) {
            &before[..quoted_start]
        } else {
            before.trim_end_matches(|c: char| {
                c.is_alphanumeric() || ".!#$%&'*+-/=?^_`{|}~".contains(c)
            })
        };
        let domain_end = after
            .find(|c: char| !(c.is_alphanumeric() || c == '.' || c == '-'))
            .unwrap_or(after.len());
        let domain = after[..domain_end].trim_end_matches('.');
        if local.len() < before.len() && !domain.is_empty() {
            out.push_str(local);
            let raw_local = before[local.len()..].trim_matches('"');
            out.extend(raw_local.chars().take(2));
            out.push_str("•••");
            rest = &after[domain.len()..];
        } else {
            out.push_str(before);
            out.push('@');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[derive(Default)]
struct History {
    seq: u64,
    alerts: VecDeque<(Instant, MobileAlert)>,
}

impl History {
    fn prune(&mut self) {
        while self
            .alerts
            .front()
            .is_some_and(|(time, _)| time.elapsed() >= RETENTION)
        {
            self.alerts.pop_front();
        }
    }
}

pub struct MobileAlertBus {
    stream_id: String,
    history: Mutex<History>,
    live: broadcast::Sender<MobileAlert>,
}

impl Default for MobileAlertBus {
    fn default() -> Self {
        Self {
            stream_id: Uuid::new_v4().to_string(),
            history: Mutex::default(),
            live: broadcast::channel(256).0,
        }
    }
}

impl MobileAlertBus {
    pub fn publish(
        &self,
        category: MobileAlertCategory,
        provider: Option<Provider>,
        title: &str,
        body: &str,
        target: MobileAlertTarget,
    ) -> MobileAlert {
        let mut history = self.history.lock().unwrap();
        history.prune();
        history.seq = history
            .seq
            .checked_add(1)
            .expect("mobile alert sequence exhausted");
        let alert = MobileAlert {
            stream_id: self.stream_id.clone(),
            seq: history.seq,
            id: Uuid::new_v4().to_string(),
            created_at_ms: Utc::now().timestamp_millis(),
            category,
            provider,
            title: public_text(title),
            body: public_text(body),
            target,
        };
        if history.alerts.len() == HISTORY_LIMIT {
            history.alerts.pop_front();
        }
        history.alerts.push_back((Instant::now(), alert.clone()));
        let _ = self.live.send(alert.clone());
        alert
    }

    /// The caller keeps the completion set with the runtime for this thread epoch.
    pub fn publish_thread_event(
        &self,
        thread: &HarnessThreadSummary,
        alerted_turns: &mut HashSet<String>,
        payload: &HarnessEventPayload,
    ) {
        if !thread.remote_shared {
            return;
        }
        let (category, title, body, approval_id) = match payload {
            HarnessEventPayload::TurnCompleted {
                turn_id, status, ..
            } if status == "completed" && alerted_turns.insert(turn_id.clone()) => (
                MobileAlertCategory::SessionDone,
                "작업 완료",
                "응답이 완료되었습니다.",
                None,
            ),
            HarnessEventPayload::ApprovalOpened { approval } => (
                MobileAlertCategory::ApprovalNeeded,
                "승인 요청",
                "승인할 요청이 있습니다.",
                Some(approval.approval_id.clone()),
            ),
            _ => return,
        };
        self.publish(
            category,
            Some(thread.provider),
            title,
            body,
            MobileAlertTarget::Thread {
                thread_id: thread.thread_id.clone(),
                thread_epoch: Some(thread.epoch.clone()),
                approval_id,
            },
        );
    }

    pub fn head_cursor(&self) -> AlertCursor {
        let mut history = self.history.lock().unwrap();
        history.prune();
        AlertCursor {
            stream_id: self.stream_id.clone(),
            seq: history.alerts.back().map_or(0, |(_, a)| a.seq),
        }
    }

    /// Return the most recent alerts in ascending cursor order.
    pub fn recent_alerts(&self, limit: usize) -> Vec<MobileAlert> {
        let mut history = self.history.lock().unwrap();
        history.prune();
        history
            .alerts
            .iter()
            .skip(history.alerts.len().saturating_sub(limit))
            .map(|(_, alert)| alert.clone())
            .collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<MobileAlert> {
        self.live.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_history_does_not_reuse_sequences() {
        let bus = MobileAlertBus::default();
        let emit = || {
            bus.publish(
                MobileAlertCategory::QuotaReset,
                None,
                "reset",
                "",
                MobileAlertTarget::Quotas,
            )
        };
        let first = emit();
        bus.history.lock().unwrap().alerts.front_mut().unwrap().0 -= RETENTION;
        assert!(bus.recent_alerts(10).is_empty());
        assert_eq!(bus.head_cursor().seq, 0);
        let next = emit();
        assert_eq!(next.stream_id, first.stream_id);
        assert_eq!(next.seq, first.seq + 1);
    }
}
