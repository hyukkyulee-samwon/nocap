use crate::models::{AccountRecord, DashboardResponse, NotificationSettings, QuotaWindow};
use chrono::{DateTime, Local, Utc};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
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

        // 4. Official upcoming Global Reset announcements (ALL 3 providers) & codex-reset.com high odds
        if settings.codex_reset_signal {
            for ur in &dashboard.news.upcoming_resets {
                let active_until = ur.end_at.or(ur.target_at);
                if ur.confidence >= 70 && active_until.is_some_and(|u| u > now) {
                    let key = format!("global-reset-{}", ur.id);
                    if self.should_fire(&key, now, 48).await {
                        let local_time = ur
                            .target_at
                            .map(|t| t.with_timezone(&Local).format("%m.%d %H:%M").to_string())
                            .unwrap_or_else(|| "곧".into());
                        enqueue_notification(
                            &format!(
                                "🚨 {} 공식 글로벌 리셋 예고 ({})",
                                ur.provider.display_name(),
                                local_time
                            ),
                            &format!(
                                "{} — \"{}\" · 리셋 전 남은 토큰을 지금 풀소진하세요!",
                                ur.author, ur.summary
                            ),
                            "open_dashboard",
                        );
                    }
                }
            }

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

    /// Lightweight in-memory reset timer evaluator (runs every 15s with ZERO API calls).
    ///
    /// Two distinct modes based on remaining quota:
    /// 1. Waiting mode (`rem <= 5%`, depleted): fires customizable countdown alerts at
    ///    60m / 30m / 15m / 5m / 1m / 0m (completed) and returns account IDs that just
    ///    completed reset so the caller can trigger a single refresh.
    /// 2. Evaporation-prevention mode (`20% <= rem < 99%`): gently warns once when there is
    ///    still usable time left (5h session: 1h before; weekly 7d: 24h & 6h before).
    pub async fn evaluate_reset_timers(
        &self,
        accounts: &[AccountRecord],
        settings: &NotificationSettings,
    ) -> Vec<String> {
        let now = Utc::now();
        let (notifications, refresh_ids) = self
            .evaluate_reset_timers_at(accounts, settings, now)
            .await;
        for (title, body) in notifications {
            enqueue_notification(&title, &body, "open_dashboard");
        }
        refresh_ids
    }

    async fn evaluate_reset_timers_at(
        &self,
        accounts: &[AccountRecord],
        settings: &NotificationSettings,
        now: DateTime<Utc>,
    ) -> (Vec<(String, String)>, Vec<String>) {
        if !settings.enabled {
            return (Vec::new(), Vec::new());
        }

        let mut fired: Vec<(String, String)> = Vec::new();
        let mut refresh_ids: Vec<String> = Vec::new();
        let mut refresh_seen: HashSet<String> = HashSet::new();

        for acc in accounts {
            if !acc.enabled {
                continue;
            }
            let provider = acc.provider.display_name();

            for win in &acc.windows {
                let (Some(rem), Some(reset_at)) = (win.remaining_percent, win.resets_at) else {
                    continue;
                };
                let secs_left = (reset_at - now).num_seconds();
                let reset_epoch_min = reset_at.timestamp() / 60;
                let reset_clock = reset_at.with_timezone(&Local).format("%H:%M").to_string();
                let is_session = is_session_window(win);
                let is_weekly = is_weekly_window(win);
                if !is_session && !is_weekly {
                    continue;
                }
                let bucket = if is_session { "5h" } else { "7d" };
                let win_short = if is_session { "5h 세션" } else { "주간 한도" };

                // ── Mode 1: Depleted / Waiting countdown (rem <= 5%) ──
                if settings.reset_countdown_enabled && rem <= 5.0 {
                    // Check each configured milestone (sorted descending; trigger window avoids startup bursts)
                    for &milestone in &[60u32, 30, 15, 5, 1, 0] {
                        if !settings.reset_countdown_minutes.contains(&milestone) {
                            continue;
                        }
                        if !in_countdown_window(secs_left, milestone) {
                            continue;
                        }
                        let key = format!(
                            "countdown-{}-{}-{}-{}",
                            acc.id, bucket, reset_epoch_min, milestone
                        );
                        if !self.should_fire(&key, now, 24).await {
                            continue;
                        }

                        if milestone == 0 {
                            // Suppress duplicate recovery alert on next API poll
                            let rec_key = format!("recovery-{}", acc.id);
                            self.sent.lock().await.insert(rec_key, now);

                            fired.push((
                                format!("✅ {} · {} 리셋 완료!", provider, win_short),
                                format!(
                                    "{} 한도가 초기화되었습니다. 지금 바로 작업을 재개하세요.",
                                    acc.label
                                ),
                            ));
                            if refresh_seen.insert(acc.id.clone()) {
                                refresh_ids.push(acc.id.clone());
                            }
                        } else {
                            let label_time = match milestone {
                                60 => "1시간",
                                30 => "30분",
                                15 => "15분",
                                5 => "5분",
                                1 => "1분",
                                _ => continue,
                            };
                            let suffix = if milestone <= 5 { "!" } else { "" };
                            fired.push((
                                format!(
                                    "⏳ {} · {} {} 뒤 리셋{}",
                                    provider, win_short, label_time, suffix
                                ),
                                format!(
                                    "{} ({}) · {}에 초기화됩니다. (현재 {:.0}% 대기 중)",
                                    acc.label, win.label, reset_clock, rem
                                ),
                            ));
                        }
                    }
                }

                // ── Mode 2: Unused-quota evaporation warning (20% <= rem < 99%) ──
                if settings.unused_quota_warning && (20.0..99.0).contains(&rem) {
                    if is_session && in_countdown_window(secs_left, 60) {
                        let key = format!("evap-5h-{}-{}-60", acc.id, reset_epoch_min);
                        if self.should_fire(&key, now, 24).await {
                            fired.push((
                                format!(
                                    "🔥 {} · 5h 세션 잔여 {:.0}% 곧 초기화",
                                    provider, rem
                                ),
                                format!(
                                    "{} · 1시간 뒤({}) 리셋됩니다. 남는 한도를 지금 소진하세요.",
                                    acc.label, reset_clock
                                ),
                            ));
                        }
                    } else if is_weekly {
                        // Prefer primary weekly window (deduped by account + reset_epoch_min)
                        for (hrs, lo, hi, when_word) in [
                            (24u32, 84_600i64, 86_460i64, "24시간 뒤"),
                            (6u32, 20_700i64, 21_660i64, "6시간 뒤"),
                        ] {
                            if (lo..=hi).contains(&secs_left) {
                                let key =
                                    format!("evap-7d-{}-{}-{}", acc.id, reset_epoch_min, hrs);
                                if self.should_fire(&key, now, 24).await {
                                    fired.push((
                                        format!(
                                            "🔥 {} · 주간 잔여 {:.0}% · {} 증발",
                                            provider, rem, when_word
                                        ),
                                        format!(
                                            "{} ({} 초기화) · 증발 전 남은 주간 한도를 우선 사용하세요.",
                                            acc.label, reset_clock
                                        ),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }

        (fired, refresh_ids)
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

fn is_session_window(win: &QuotaWindow) -> bool {
    if let Some(s) = win.window_seconds {
        if s <= 21_600 {
            return true;
        }
    }
    let l = win.label.to_lowercase();
    l.contains("5h") || l.contains("session")
}

fn is_weekly_window(win: &QuotaWindow) -> bool {
    if let Some(s) = win.window_seconds {
        if s >= 86_400 {
            return true;
        }
    }
    let l = win.label.to_lowercase();
    l.contains("weekly") || l.contains("7d")
}

fn in_countdown_window(secs_left: i64, milestone_mins: u32) -> bool {
    match milestone_mins {
        60 => (3_480..=3_615).contains(&secs_left),
        30 => (1_680..=1_815).contains(&secs_left),
        15 => (810..=915).contains(&secs_left),
        5 => (240..=315).contains(&secs_left),
        1 => (20..=75).contains(&secs_left),
        0 => (-120..=15).contains(&secs_left),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AccountSource, BillingInfo, ProviderKind};
    use chrono::Duration;

    fn make_acc(rem: f64, window_secs: u64, label: &str, secs_until_reset: i64) -> AccountRecord {
        let now = Utc::now();
        AccountRecord {
            id: "acc-1".into(),
            provider: ProviderKind::Claude,
            source: AccountSource::OAuth,
            label: "test@example.com".into(),
            email: None,
            plan: Some("Max 5x".into()),
            native_app_note: None,
            task_tags: vec![],
            billing: BillingInfo::default(),
            manual_banked_resets: vec![],
            api_banked_resets: vec![],
            windows: vec![QuotaWindow {
                id: "w1".into(),
                label: label.into(),
                remaining_percent: Some(rem),
                used_percent: Some(100.0 - rem),
                window_seconds: Some(window_secs),
                resets_at: Some(now + Duration::seconds(secs_until_reset)),
                extra_note: None,
            }],
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: Some(now),
            last_error: None,
            enabled: true,
            credentials: None,
        }
    }

    #[tokio::test]
    async fn depleted_session_fires_all_countdown_steps_once_without_retroactive_burst() {
        let notifier = Notifier::new();
        let settings = NotificationSettings::default();
        let base = Utc::now();
        let mut acc = make_acc(0.0, 18_000, "Session (5h)", 3600);
        acc.windows[0].resets_at = Some(base + Duration::seconds(3600));

        // 15m left -> ONLY 15m fires (60m and 30m must NOT retroactively fire!)
        let (f15, r15) = notifier
            .evaluate_reset_timers_at(&[acc.clone()], &settings, base + Duration::seconds(2700))
            .await;
        assert_eq!(f15.len(), 1);
        assert!(f15[0].0.contains("15분"));
        assert!(r15.is_empty());

        // Repeat 15s later -> deduped, 0 alerts
        let (f15_dup, _) = notifier
            .evaluate_reset_timers_at(&[acc.clone()], &settings, base + Duration::seconds(2715))
            .await;
        assert!(f15_dup.is_empty());

        // 5m left -> 5m alert
        let (f5, _) = notifier
            .evaluate_reset_timers_at(&[acc.clone()], &settings, base + Duration::seconds(3300))
            .await;
        assert_eq!(f5.len(), 1);
        assert!(f5[0].0.contains("5분"));

        // 1m left -> 1m alert
        let (f1, _) = notifier
            .evaluate_reset_timers_at(&[acc.clone()], &settings, base + Duration::seconds(3540))
            .await;
        assert_eq!(f1.len(), 1);
        assert!(f1[0].0.contains("1분"));

        // 0m (completed) -> completion alert + triggers single refresh
        let (f0, r0) = notifier
            .evaluate_reset_timers_at(&[acc], &settings, base + Duration::seconds(3602))
            .await;
        assert_eq!(f0.len(), 1);
        assert!(f0[0].0.contains("리셋 완료"));
        assert_eq!(r0, vec!["acc-1".to_string()]);
    }

    #[tokio::test]
    async fn unused_quota_mode_warns_only_at_1h_for_5h_and_never_spams_at_5m_or_100pct() {
        let notifier = Notifier::new();
        let settings = NotificationSettings::default();
        let base = Utc::now();

        // 55% remaining on 5h session
        let mut acc = make_acc(55.0, 18_000, "Session (5h)", 3600);
        acc.windows[0].resets_at = Some(base + Duration::seconds(3600));

        // At 1h left -> evaporation warning fires
        let (f60, _) = notifier
            .evaluate_reset_timers_at(&[acc.clone()], &settings, base)
            .await;
        assert_eq!(f60.len(), 1);
        assert!(f60[0].0.contains("55%"));

        // At 15m / 5m / 1m left -> NO spam when quota is still available!
        for offset in [2700, 3300, 3540] {
            let (f, _) = notifier
                .evaluate_reset_timers_at(&[acc.clone()], &settings, base + Duration::seconds(offset))
                .await;
            assert!(f.is_empty(), "Unexpected alert at offset {offset}: {:?}", f);
        }

        // Untouched 100% session -> NO alert even at 1h
        let mut idle = make_acc(100.0, 18_000, "Session (5h)", 3600);
        idle.id = "acc-idle".into();
        idle.windows[0].resets_at = Some(base + Duration::seconds(3600));
        let (f_idle, _) = notifier
            .evaluate_reset_timers_at(&[idle], &settings, base)
            .await;
        assert!(f_idle.is_empty());
    }

    #[tokio::test]
    async fn weekly_evaporation_warns_at_24h_and_6h() {
        let notifier = Notifier::new();
        let settings = NotificationSettings::default();
        let base = Utc::now();

        let mut acc = make_acc(68.0, 604_800, "Weekly (7d)", 86_400);
        acc.windows[0].resets_at = Some(base + Duration::seconds(86_400));

        let (f24, _) = notifier
            .evaluate_reset_timers_at(&[acc.clone()], &settings, base)
            .await;
        assert_eq!(f24.len(), 1);
        assert!(f24[0].0.contains("24시간"));

        let (f6, _) = notifier
            .evaluate_reset_timers_at(
                &[acc],
                &settings,
                base + Duration::seconds(86_400 - 21_600),
            )
            .await;
        assert_eq!(f6.len(), 1);
        assert!(f6[0].0.contains("6시간"));
    }
}
