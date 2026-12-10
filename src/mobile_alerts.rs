//! Ephemeral alerts for paired devices; history and broadcast share one lock to preserve order.
use chat_protocol::{
    AlertCursor, HarnessEventPayload, HarnessThreadSummary, MobileAlert, MobileAlertCategory,
    MobileAlertTarget, Provider,
};
use chrono::Utc;
use std::{
    collections::{HashSet, VecDeque},
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::sync::broadcast;
use uuid::Uuid;

const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
pub const HISTORY_LIMIT: usize = 512;

/// Mask email addresses in labels/bodies while preserving surrounding text.
pub fn public_text(input: &str) -> String {
    if !input.contains('@') {
        return input.to_owned();
    }
    let (mut out, mut rest) = (String::with_capacity(input.len()), input);
    while let Some((before, after)) = rest.split_once('@') {
        let local = before.strip_suffix('"').and_then(|s| s.rfind('"')).map(|i| &before[..i]).unwrap_or_else(|| {
            before.trim_end_matches(|c: char| c.is_alphanumeric() || ".!#$%&'*+-/=?^_`{|}~".contains(c))
        });
        let dom_end = after.find(|c: char| !(c.is_alphanumeric() || c == '.' || c == '-')).unwrap_or(after.len());
        let domain = after[..dom_end].trim_end_matches('.');
        if local.len() < before.len() && !domain.is_empty() {
            out.push_str(local);
            out.extend(before[local.len()..].trim_matches('"').chars().take(2));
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

pub struct MobileAlertBus {
    stream_id: String,
    history: Mutex<History>,
    live: broadcast::Sender<MobileAlert>,
}

impl Default for MobileAlertBus {
    fn default() -> Self {
        Self { stream_id: Uuid::new_v4().to_string(), history: Mutex::default(), live: broadcast::channel(256).0 }
    }
}

impl MobileAlertBus {
    fn lock_pruned(&self) -> MutexGuard<'_, History> {
        let mut h = self.history.lock().unwrap_or_else(|e| e.into_inner());
        while h.alerts.front().is_some_and(|(t, _)| t.elapsed() >= RETENTION) {
            h.alerts.pop_front();
        }
        h
    }

    pub fn publish(
        &self,
        category: MobileAlertCategory,
        provider: Option<Provider>,
        title: &str,
        body: &str,
        target: MobileAlertTarget,
    ) -> MobileAlert {
        let mut h = self.lock_pruned();
        h.seq = h.seq.checked_add(1).expect("mobile alert sequence exhausted");
        let alert = MobileAlert {
            stream_id: self.stream_id.clone(),
            seq: h.seq,
            id: Uuid::new_v4().to_string(),
            created_at_ms: Utc::now().timestamp_millis(),
            category,
            provider,
            title: public_text(title),
            body: public_text(body),
            target,
        };
        if h.alerts.len() >= HISTORY_LIMIT {
            h.alerts.pop_front();
        }
        h.alerts.push_back((Instant::now(), alert.clone()));
        let _ = self.live.send(alert.clone());
        alert
    }

    pub fn publish_thread_event(
        &self,
        thread: &HarnessThreadSummary,
        alerted_turns: &mut HashSet<String>,
        payload: &HarnessEventPayload,
    ) {
        if !thread.remote_shared {
            return;
        }
        let (cat, title, body, approval_id) = match payload {
            HarnessEventPayload::TurnCompleted { turn_id, status, .. }
                if status == "completed" && alerted_turns.insert(turn_id.clone()) =>
            {
                (MobileAlertCategory::SessionDone, "작업 완료", "응답이 완료되었습니다.", None)
            }
            HarnessEventPayload::ApprovalOpened { approval } => {
                (MobileAlertCategory::ApprovalNeeded, "승인 요청", "승인할 요청이 있습니다.", Some(approval.approval_id.clone()))
            }
            _ => return,
        };
        self.publish(cat, Some(thread.provider), title, body, MobileAlertTarget::Thread {
            thread_id: thread.thread_id.clone(),
            thread_epoch: Some(thread.epoch.clone()),
            approval_id,
        });
    }

    pub fn head_cursor(&self) -> AlertCursor {
        let h = self.lock_pruned();
        AlertCursor { stream_id: self.stream_id.clone(), seq: h.alerts.back().map_or(0, |(_, a)| a.seq) }
    }

    pub fn recent_alerts(&self, limit: usize) -> Vec<MobileAlert> {
        let h = self.lock_pruned();
        h.alerts.iter().skip(h.alerts.len().saturating_sub(limit)).map(|(_, a)| a.clone()).collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<MobileAlert> {
        self.live.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_history_does_not_reuse_sequences_and_masks_emails() {
        let bus = MobileAlertBus::default();
        let emit = || bus.publish(MobileAlertCategory::QuotaReset, None, "reset", "a@b.com", MobileAlertTarget::Quotas);
        let first = emit();
        assert_eq!(first.body, "a•••");
        bus.history.lock().unwrap().alerts.front_mut().unwrap().0 -= RETENTION;
        assert!(bus.recent_alerts(10).is_empty() && bus.head_cursor().seq == 0);
        let next = emit();
        assert_eq!((next.stream_id, next.seq), (first.stream_id, first.seq + 1));
        assert_eq!(public_text("no email"), "no email");
        assert_eq!(public_text("hi \"alice\"@ex.com!"), "hi al•••!");
    }
}
