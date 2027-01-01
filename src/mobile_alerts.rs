//! Ephemeral alerts for paired devices; history and broadcast share one lock to preserve order.
use chat_protocol::{
    AlertCursor, HarnessEventPayload, HarnessThreadSummary, MobileAlert, MobileAlertCategory,
    MobileAlertTarget, Provider,
};
use chrono::Utc;
use std::{
    collections::{HashSet, VecDeque},
    sync::{Mutex, MutexGuard, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant},
};
use tokio::sync::broadcast;
use uuid::Uuid;

const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
pub const HISTORY_LIMIT: usize = 512;

/// Mask email addresses in labels/bodies while preserving surrounding text.
#[optimize(speed)]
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
    bot_decision_revision: u64,
    alerts: VecDeque<(Instant, MobileAlert)>,
}

#[path = "session_snooze.rs"]
mod session_snooze;

pub struct MobileAlertBus {
    pub snoozes: session_snooze::SessionSnoozes,
    stream_id: String,
    history: Mutex<History>,
    live: broadcast::Sender<MobileAlert>,
    session_done: AtomicBool,
}

impl Default for MobileAlertBus {
    fn default() -> Self {
        Self { snoozes: Default::default(), stream_id: Uuid::new_v4().to_string(), history: Mutex::default(), live: broadcast::channel(256).0, session_done: AtomicBool::new(true) }
    }
}

impl MobileAlertBus {
    pub(crate) fn set_session_done_enabled(&self, enabled: bool) {
        self.session_done.store(enabled, Ordering::Relaxed);
    }

    pub(crate) fn session_done_enabled(&self) -> bool {
        self.session_done.load(Ordering::Relaxed)
    }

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
        self.publish_at(category, provider, title, body, target, None, None)
    }

    pub fn publish_archive_completion(&self, provider: Provider, session_id: &str) -> MobileAlert {
        // Keep labels and filesystem details off the lock screen. Only forward an opaque archive id.
        let id = (!session_id.is_empty() && session_id.len() <= 128 && !session_id.starts_with('-')
            && session_id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')))
            .then(|| session_id.to_owned());
        self.publish_at(MobileAlertCategory::SessionDone, Some(provider), "작업 완료",
            "데스크톱 세션의 응답이 완료되었습니다.", MobileAlertTarget::Inbox, None, id)
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_at(
        &self, category: MobileAlertCategory, provider: Option<Provider>, title: &str, body: &str,
        target: MobileAlertTarget, approval_opened_seq: Option<u64>, session_id: Option<String>,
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
            session_id,
            approval_opened_seq,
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
                if status == "completed" && self.session_done_enabled() && !self.snoozes.muted(&thread.thread_id) && alerted_turns.insert(turn_id.clone()) =>
            {
                (MobileAlertCategory::SessionDone, "작업 완료", "응답이 완료되었습니다.", None)
            }
            HarnessEventPayload::ApprovalOpened { approval } => {
                (MobileAlertCategory::ApprovalNeeded, "승인 요청", "승인할 요청이 있습니다.", Some(approval.approval_id.clone()))
            }
            _ => return,
        };
        // The harness publishes the alert just before applying this event to the thread.
        let opened_seq = approval_id.as_ref().map(|_| thread.last_seq + 1);
        self.publish_at(cat, Some(thread.provider), title, body, MobileAlertTarget::Thread {
            thread_id: thread.thread_id.clone(),
            thread_epoch: Some(thread.epoch.clone()),
            approval_id,
        }, opened_seq, None);
    }

    /// Route the notification back to the blocked thread so visibility and
    /// epoch checks still apply if the user unshares or replaces it.
    #[cfg_attr(not(test), allow(dead_code))] // Host opt-in, like the relay routes.
    pub fn publish_relay_suggested(&self, thread: &HarnessThreadSummary, target: Provider, detail: &str) {
        if !thread.remote_shared || target == thread.provider { return; }
        let title = format!("{} 한도 도달 · {}로 이어하기", thread.provider.display_name(), target.display_name());
        // A lock-screen suggestion needs only a short public reason. Avoid
        // forwarding provider diagnostics or opaque credentials.
        let reason = detail.lines().next().unwrap_or_default().trim();
        let body = if reason.is_empty() || reason.chars().count() > 240
            || reason.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '.')).any(|word| word.len() >= 24)
        {
            "이어서 진행할 작업을 확인하세요."
        } else { reason };
        self.publish(MobileAlertCategory::QuotaReset, Some(thread.provider), &title, body, MobileAlertTarget::Thread {
            thread_id: thread.thread_id.clone(),
            thread_epoch: Some(thread.epoch.clone()),
            approval_id: None,
        });
    }

    /// Stops replaying a bot approval request that can no longer be acted on to phones that reconnect.
    pub fn retract_needs_you(&self, item_id: &str) {
        let mut h = self.lock_pruned();
        // A pending decision can outlive the alert history. Wake the list even in that case.
        h.bot_decision_revision = h.bot_decision_revision.wrapping_add(1);
        h.alerts.retain(|(_, a)| {
            !matches!(&a.target, MobileAlertTarget::Bots { needs_you_id: Some(id), .. } if id == item_id)
        });
    }

    pub fn bot_decision_revision(&self) -> u64 { self.lock_pruned().bot_decision_revision }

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
    fn archive_completion_carries_only_the_archive_key_and_preserves_old_inbox_behavior() {
        let bus = MobileAlertBus::default();
        let a = bus.publish_archive_completion(Provider::Claude, "same-title-A");
        let b = bus.publish_archive_completion(Provider::Claude, "same-title-B");
        assert_eq!(a.body, b.body);
        assert_ne!(a.session_id, b.session_id);
        assert_eq!(a.session_id.as_deref(), Some("same-title-A"));
        assert_eq!(a.target, MobileAlertTarget::Inbox);
        let mut wire = serde_json::to_value(&a).unwrap();
        assert_eq!(wire["session_id"], "same-title-A");
        wire.as_object_mut().unwrap().remove("session_id");
        assert!(serde_json::from_value::<MobileAlert>(wire).unwrap().session_id.is_none());
        assert!(bus.publish_archive_completion(Provider::Claude, "/private/project").session_id.is_none());
    }

    #[test]
    fn muting_completions_keeps_approval_requests_live() {
        let bus = MobileAlertBus::default();
        let thread = serde_json::from_value(serde_json::json!({
            "thread_id":"chat","provider":"codex","title":"chat","epoch":"epoch","remote_shared":true,
            "status":"idle","settings":{"provider":"codex"},"last_seq":10,"updated_at":"now"
        })).unwrap();
        let mut seen = HashSet::new();
        let done = HarnessEventPayload::TurnCompleted { turn_id: "turn".into(), status: "completed".into(), error: None };
        let open = HarnessEventPayload::ApprovalOpened { approval: serde_json::from_value(serde_json::json!({
            "approval_id":"ask","thread_id":"chat","provider":"codex","kind":"user_input",
            "title":"ask","revision":1,"created_at":"now"
        })).unwrap() };
        bus.set_session_done_enabled(false);
        bus.publish_thread_event(&thread, &mut seen, &done);
        bus.publish_thread_event(&thread, &mut seen, &open);
        assert_eq!(bus.head_cursor().seq, 1);
        assert_eq!(bus.recent_alerts(1)[0].category, MobileAlertCategory::ApprovalNeeded);
        assert_eq!(bus.recent_alerts(1)[0].approval_opened_seq, Some(11));
        bus.set_session_done_enabled(true);
        let until = bus.snoozes.update("chat", 15, 0).unwrap();
        bus.publish_thread_event(&thread, &mut seen, &done);
        bus.publish_thread_event(&thread, &mut seen, &open);
        assert_eq!(bus.head_cursor().seq, 2);
        assert_eq!(bus.recent_alerts(1)[0].category, MobileAlertCategory::ApprovalNeeded);
        bus.snoozes.update("chat", 0, until).unwrap();
        bus.set_session_done_enabled(true);
        bus.publish_thread_event(&thread, &mut seen, &done);
        assert_eq!(bus.recent_alerts(1)[0].category, MobileAlertCategory::SessionDone);
    }

    #[test]
    fn relay_suggestions_are_shared_only_and_target_the_source_epoch() {
        let bus = MobileAlertBus::default();
        let mut thread = HarnessThreadSummary {
            thread_id: "source".into(), epoch: "epoch".into(), provider: Provider::Codex,
            native_resume_id: None, title: "private title".into(), cwd: None, remote_shared: false,
            status: chat_protocol::ThreadRunStatus::Idle, active_turn_id: None, pending_approval_count: 0,
            settings: chat_protocol::ProviderSettings::default_for(Provider::Codex), last_seq: 0,
            last_completed_seq: None, last_completed_turn_id: None, updated_at: String::new(), model: None, last_error: None,
            api_credit_route: None, parent_thread_id: None, interrupted_reason: None,
            native_synced_at: None, native_synced_message_count: None, detached_from_native: false,
            cli_sessions: vec![], checkout_root: None,
        };
        bus.publish_relay_suggested(&thread, Provider::Claude, "private");
        assert!(bus.recent_alerts(1).is_empty());
        thread.remote_shared = true;
        bus.publish_relay_suggested(&thread, Provider::Claude, "Limit fixture@example.invalid\nprivate");
        let alert = bus.recent_alerts(1).pop().unwrap();
        assert_eq!(alert.category, MobileAlertCategory::QuotaReset);
        assert!(alert.title.contains(Provider::Claude.display_name()));
        assert_eq!(alert.body, "Limit fi•••");
        bus.publish_relay_suggested(&thread, Provider::Claude, "sk-synthetic0123456789abcdefghijklmnop");
        assert!(!bus.recent_alerts(1)[0].body.contains("sk-synthetic"));
        assert_eq!(alert.target, MobileAlertTarget::Thread {
            thread_id: thread.thread_id, thread_epoch: Some(thread.epoch), approval_id: None,
        });
    }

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

    #[test]
    fn retracted_bot_requests_are_not_replayed_and_sequences_still_advance() {
        let bus = MobileAlertBus::default();
        let ask = |id: Option<&str>| bus.publish(MobileAlertCategory::ApprovalNeeded, None, "t", "b", MobileAlertTarget::Bots {
            bot_id: Some("bot".into()), needs_you_id: id.map(str::to_owned),
        });
        let (kept, gone, run_done) = (ask(Some("keep")), ask(Some("gone")), ask(None));
        assert_eq!(bus.bot_decision_revision(), 0);
        bus.retract_needs_you("gone");
        assert_eq!(bus.bot_decision_revision(), 1);
        bus.retract_needs_you("unknown");
        assert_eq!(bus.bot_decision_revision(), 2);
        let left: Vec<_> = bus.recent_alerts(10).into_iter().map(|a| a.id).collect();
        assert_eq!(left, [kept.id, run_done.id]);
        assert!(!left.contains(&gone.id));
        assert_eq!(ask(None).seq, 4);
    }
}
