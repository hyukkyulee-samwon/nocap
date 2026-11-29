use crate::models::{DashboardResponse, NotificationSettings};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Mutex as StdMutex, OnceLock};
use tokio::sync::Mutex;

#[derive(Debug, Clone, Serialize)]
pub struct PendingNotification {
    pub id: String,
    pub title: String,
    pub body: String,
    /// Action routed by native macOS NocapApp when the user clicks the notification:
    /// - "open_update" -> opens Settings -> General & Updates
    /// - "open_dashboard" -> brings nocap window to front
    pub action: String,
}

fn pending_queue() -> &'static StdMutex<Vec<PendingNotification>> {
    static QUEUE: OnceLock<StdMutex<Vec<PendingNotification>>> = OnceLock::new();
    QUEUE.get_or_init(|| StdMutex::new(Vec::new()))
}

/// Enqueue a native macOS notification to be delivered by `nocap.app` via `UNUserNotificationCenter`
/// (with nocap's own app icon and click-to-open routing — never Script Editor / osascript!).
pub fn enqueue_notification(title: &str, body: &str, action: &str) {
    if let Ok(mut q) = pending_queue().lock() {
        // Bound queue size in case nocap is running headless without the macOS app wrapper
        if q.len() >= 20 {
            q.remove(0);
        }
        q.push(PendingNotification {
            id: uuid::Uuid::new_v4().to_string(),
            title: title.to_owned(),
            body: body.to_owned(),
            action: action.to_owned(),
        });
    }
}

pub fn drain_pending_notifications() -> Vec<PendingNotification> {
    if let Ok(mut q) = pending_queue().lock() {
        std::mem::take(&mut *q)
    } else {
        Vec::new()
    }
}

pub struct Notifier {
    /// Dedup map: alert_key -> last_sent_at
    sent: Mutex<HashMap<String, DateTime<Utc>>>,
    /// Track previous session % per account to detect 5h recovery
    prev_session: Mutex<HashMap<String, f64>>,
}

impl Notifier {
    pub fn new() -> Self {
        Self {
            sent: Mutex::new(HashMap::new()),
            prev_session: Mutex::new(HashMap::new()),
        }
    }

    pub async fn send_test(&self) -> Result<(), String> {
        enqueue_notification(
            "nocap Alert Test",
            "Click any alert to jump straight into nocap — for expiring Banked Resets, D-3 renewals, and updates.",
            "open_dashboard",
        );
        Ok(())
    }

    pub async fn evaluate(&self, dashboard: &DashboardResponse, settings: &NotificationSettings) {
        if !settings.enabled {
            return;
        }
        let now = Utc::now();

        for acc in &dashboard.accounts {
            if !acc.enabled {
                continue;
            }

            // 1. Banked Reset expiring within 24h
            if settings.banked_expiry_24h {
                if let Some(hrs) = acc.earliest_banked_expiry_hours {
                    if hrs > 0.0 && hrs <= 24.0 {
                        let key = format!("banked-24h-{}", acc.id);
                        if self.should_fire(&key, now, 12).await {
                            enqueue_notification(
                                &format!("Banked Reset Expiring · {}", acc.label),
                                &format!(
                                    "{} Banked Reset expires in ~{:.0}h. Burn your current quota and trigger it before it evaporates.",
                                    acc.token_estimate.tier_label,
                                    hrs.max(1.0)
                                ),
                                "open_dashboard",
                            );
                        }
                    }
                }
            }

            // 2. Billing renewal D-3
            if settings.renewal_d3 {
                if let Some(days) = acc.renewal_days_left {
                    if (0..=3).contains(&days) {
                        let key = format!(
                            "renewal-{}-{}",
                            acc.id,
                            acc.next_renewal_iso.as_deref().unwrap_or("")
                        );
                        if self.should_fire(&key, now, 24).await {
                            enqueue_notification(
                                &format!("Renewal D-{} · {}", days, acc.label),
                                &format!(
                                    "{} ({}) renews in {}d. Check your remaining quota before billing.",
                                    acc.provider_name, acc.token_estimate.tier_label, days
                                ),
                                "open_dashboard",
                            );
                        }
                    }
                }
            }

            // 3. 5h session recovery (from <=15% to >=95%)
            if settings.session_recovery {
                let session_rem = acc
                    .windows
                    .iter()
                    .find(|w| w.window_seconds == Some(18000) || w.label.to_lowercase().contains("5h"))
                    .and_then(|w| w.remaining_percent);
                if let Some(curr) = session_rem {
                    let mut prev_map = self.prev_session.lock().await;
                    let prev = prev_map.insert(acc.id.clone(), curr);
                    drop(prev_map);
                    if let Some(p) = prev {
                        if p <= 15.0 && curr >= 95.0 {
                            let key = format!("recovery-{}", acc.id);
                            if self.should_fire(&key, now, 3).await {
                                enqueue_notification(
                                    &format!("5h Quota Recovered · {}", acc.label),
                                    &format!(
                                        "{} session window is back to {:.0}%.",
                                        acc.provider_name, curr
                                    ),
                                    "open_dashboard",
                                );
                            }
                        }
                    }
                }
            }
        }

        // 4. codex-reset.com high reset probability (>= 50%)
        if settings.codex_reset_signal {
            if let Some(prob) = dashboard
                .news
                .codex_forecast
                .as_ref()
                .and_then(|f| f.prob_24h)
            {
                if prob >= 50 {
                    let key = "codex-prob-50".to_owned();
                    if self.should_fire(&key, now, 12).await {
                        enqueue_notification(
                            &format!("Codex Global Reset Odds {}%", prob),
                            "codex-reset.com 24h odds are elevated — cook your remaining Codex quota now.",
                            "open_dashboard",
                        );
                    }
                }
            }
        }
    }

    async fn should_fire(&self, key: &str, now: DateTime<Utc>, cooldown_hours: i64) -> bool {
        let mut guard = self.sent.lock().await;
        if let Some(last) = guard.get(key) {
            if (now - *last).num_hours() < cooldown_hours {
                return false;
            }
        }
        guard.insert(key.to_owned(), now);
        true
    }
}
