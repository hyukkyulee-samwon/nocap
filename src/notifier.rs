use crate::advisor::format_local_reset_ko_en;
use crate::harness::mobile_alerts::MobileAlertBus;
use crate::models::{
    AccountRecord, DashboardResponse, NotificationSettings, ProviderKind, PublicAccount,
    Session5hMode, UpcomingGlobalReset, is_aggregate_weekly_window, is_primary_5h_window,
};
use chat_protocol::{MobileAlertCategory, MobileAlertTarget};
use chrono::{DateTime, Local, Utc};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use tokio::sync::Mutex;

#[derive(Debug, Clone, Serialize)]
pub struct NotificationSessionTarget {
    pub provider: ProviderKind,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deep_link_url: Option<String>,
    /// Isolated per-account `Claude.app` profile (`--user-data-dir`) that owns this session, so a
    /// notification click targets that exact window instead of whichever Claude instance macOS picks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_profile_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingNotification {
    pub id: String,
    pub title: String,
    pub body: String,
    /// Action routed by native macOS NocapApp when the user clicks the notification:
    /// - "open_update" -> opens Settings -> General & Updates
    /// - "open_session_chat" -> jumps directly into that session's chat in Codex/Claude/Antigravity
    /// - "open_sessions" -> opens nocap Sessions tab (for grouped multi-session alerts)
    /// - "open_dashboard" -> brings nocap window to front
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_target: Option<NotificationSessionTarget>,
}

fn pending_queue() -> &'static StdMutex<Vec<PendingNotification>> {
    static QUEUE: OnceLock<StdMutex<Vec<PendingNotification>>> = OnceLock::new();
    QUEUE.get_or_init(|| StdMutex::new(Vec::new()))
}

/// Enqueue a native macOS notification to be delivered by `nocap.app` via `UNUserNotificationCenter`
/// (with nocap's own app icon and click-to-open routing — never Script Editor / osascript!).
pub fn enqueue_notification(title: &str, body: &str, action: &str) {
    enqueue_notification_with_target(title, body, action, None);
}

/// Enqueue a single-session completion notification that jumps directly to that conversation in
/// the native AI app (Codex / Claude / Antigravity) when clicked on macOS.
pub fn enqueue_session_notification(
    title: &str,
    body: &str,
    target: NotificationSessionTarget,
) {
    enqueue_notification_with_target(title, body, "open_session_chat", Some(target));
}

fn enqueue_notification_with_target(
    title: &str,
    body: &str,
    action: &str,
    session_target: Option<NotificationSessionTarget>,
) {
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
            session_target,
        });
    }
    // Mirror alert to paired Telegram bot if configured (non-blocking)
    crate::telegram::forward_notification(title, body, action);
}

pub fn drain_pending_notifications() -> Vec<PendingNotification> {
    if let Ok(mut q) = pending_queue().lock() {
        std::mem::take(&mut *q)
    } else {
        Vec::new()
    }
}

type WeeklyWindowSnapshot = (f64, Option<DateTime<Utc>>);

pub struct Notifier {
    mobile: Arc<MobileAlertBus>,
    /// Dedup map: alert_key -> last_sent_at
    sent: Mutex<HashMap<String, DateTime<Utc>>>,
    /// Track previous session % per account to detect 5h recovery
    prev_session: Mutex<HashMap<(String, String), f64>>,
    /// Track previous weekly (7d) window `(remaining_pct, resets_at)` per account to detect unexpected early/global resets
    prev_weekly: Mutex<HashMap<String, WeeklyWindowSnapshot>>,
    /// Track canonical IDs of immediate official global reset posts already observed
    seen_official_resets: Mutex<Option<HashSet<String>>>,
    /// Track previous #1 Burn Priority recommendation (account_id, score)
    prev_top_rec: Mutex<Option<(String, f64)>>,
    /// Track previous service status indicator per provider name to detect outages & recoveries
    prev_service_status: Mutex<HashMap<String, String>>,
    /// Track previous Banked Reset count per account to detect newly granted credits & manual redemptions
    prev_banked_counts: Mutex<HashMap<String, usize>>,
    /// Track previous Extra Credits balance per account to warn when 0% weekly starts burning paid credits
    prev_extra_credits: Mutex<HashMap<String, f64>>,
}

impl Notifier {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::with_mobile_alerts(Arc::default())
    }

    pub fn with_mobile_alerts(mobile: Arc<MobileAlertBus>) -> Self {
        Self {
            mobile,
            sent: Mutex::new(HashMap::new()),
            prev_session: Mutex::new(HashMap::new()),
            prev_weekly: Mutex::new(HashMap::new()),
            seen_official_resets: Mutex::new(None),
            prev_top_rec: Mutex::new(None),
            prev_service_status: Mutex::new(HashMap::new()),
            prev_banked_counts: Mutex::new(HashMap::new()),
            prev_extra_credits: Mutex::new(HashMap::new()),
        }
    }

    fn publish_quota(&self, provider: Option<ProviderKind>, title: &str, body: &str) {
        self.mobile.publish(
            MobileAlertCategory::QuotaReset,
            provider.map(crate::chat_api::map_provider),
            title,
            body,
            MobileAlertTarget::Quotas,
        );
    }

    pub fn timer_started(&self, account: &AccountRecord, window: &str) {
        self.publish_quota(
            Some(account.provider),
            "⏱️ 5h 타이머 시동",
            &format!("{} · {}", account.label, window),
        );
    }

    fn quota_alert(&self, provider: ProviderKind, message: (String, String)) -> (String, String) {
        self.publish_quota(Some(provider), &message.0, &message.1);
        message
    }

    pub async fn send_test(&self) -> Result<(), String> {
        self.publish_quota(
            None,
            "nocap 알림 테스트",
            "모바일 쿼터 알림이 연결되었습니다.",
        );
        enqueue_notification(
            "nocap 알림 테스트",
            "글로벌 리셋 예고, 소진 1순위 변경, 리셋권 만료, 서비스 장애 알림을 이렇게 바로 받습니다.",
            "open_dashboard",
        );
        Ok(())
    }

    pub async fn evaluate(&self, dashboard: &DashboardResponse, settings: &NotificationSettings) {
        let mut eval_settings = settings.clone();
        eval_settings.enabled = true;
        let alerts = self.evaluate_at(dashboard, &eval_settings, Utc::now()).await;
        if settings.enabled {
            for (title, body) in alerts {
                enqueue_notification(&title, &body, "open_dashboard");
            }
        }
    }

    async fn evaluate_at(
        &self,
        dashboard: &DashboardResponse,
        settings: &NotificationSettings,
        now: DateTime<Utc>,
    ) -> Vec<(String, String)> {
        if !settings.enabled {
            return Vec::new();
        }
        let mut fired: Vec<(String, String)> = Vec::new();

        for acc in &dashboard.accounts {
            let weekly_only = acc.session_5h_mode == Some(Session5hMode::WeeklyOnly);
            let session_windows = acc.windows.iter().filter(|w| !weekly_only && is_primary_5h_window(w));
            if acc.last_error.is_none() {
                self.prev_session.lock().await.retain(|(account_id, window_id), _| {
                    account_id != &acc.id || session_windows.clone().any(|w| &w.id == window_id)
                });
            }
            if !acc.enabled {
                continue;
            }

            // Track banked reset count unconditionally so manual banked-reset redemptions
            // are never misclassified as unannounced global resets.
            let curr_banked_count = acc.banked_resets.len();
            let prev_banked_count = {
                let mut counts_guard = self.prev_banked_counts.lock().await;
                counts_guard.insert(acc.id.clone(), curr_banked_count)
            };
            let banked_redeemed = prev_banked_count.is_some_and(|prev| curr_banked_count < prev);

            // 1. Banked Reset expiring within 24h + newly granted Banked Reset credit detection
            if settings.banked_expiry_24h {
                if let Some(prev) = prev_banked_count {
                    if curr_banked_count > prev {
                        let added = curr_banked_count - prev;
                        let key = format!("banked-grant-{}-{}", acc.id, curr_banked_count);
                        if self.should_fire(&key, now, 12).await {
                            fired.push(self.quota_alert(acc.provider, (
                                format!("🎁 새 리셋권 지급 · {}", acc.provider_name),
                                format!(
                                    "{}에 Banked Reset +{}개 추가됨 (총 {}개 보유) — 만료일을 확인하세요!",
                                    acc.label, added, curr_banked_count
                                ),
                            )));
                        }
                    }
                }

                // Ordinary expiry and subscription cutoff can fall on different deadlines.
                for cutoff_by_sub in [false, true] {
                    let deadline = acc
                        .banked_resets
                        .iter()
                        .filter(|b| b.cutoff_by_subscription.unwrap_or(false) == cutoff_by_sub)
                        .filter_map(|b| b.effective_expires_at.or(b.expires_at))
                        .filter(|&at| at > now)
                        .min();
                    let Some(at) = deadline else { continue };
                    let remaining = at - now;
                    if remaining > chrono::Duration::hours(24) {
                        continue;
                    }
                    let key = format!("banked-24h-{}-{cutoff_by_sub}-{at}", acc.id);
                    if !self.should_fire(&key, now, 12).await {
                        continue;
                    }
                    let hrs = (remaining.num_seconds() as f64 / 3600.0).max(1.0);
                    let (title, body) = if cutoff_by_sub {
                        (
                            format!("🚨 구독 종료로 리셋권 24시간 내 소멸 · {}", acc.label),
                            format!(
                                "{} 구독이 약 {:.0}시간 뒤 종료되며 미사용 Claude 리셋권이 강제 소멸됩니다. 현재 한도를 소진하고 바로 발동하세요!",
                                acc.token_estimate.tier_label, hrs
                            ),
                        )
                    } else {
                        (
                            format!("⏰ 리셋권 24시간 내 만료 · {}", acc.label),
                            format!(
                                "{} Banked Reset이 약 {:.0}시간 뒤 소멸됩니다. 현재 한도를 소진하고 발동하세요!",
                                acc.token_estimate.tier_label, hrs
                            ),
                        )
                    };
                    fired.push(self.quota_alert(acc.provider, (title, body)));
                }
            }

            // 2. Billing renewal D-3 OR non-renewing subscription end warning
            if settings.renewal_d3 {
                if let Some(days) = acc.renewal_days_left {
                    let is_ending = !acc.billing.auto_renew;
                    let claude_banked_at_risk = acc.provider == crate::models::ProviderKind::Claude
                        && !acc.banked_resets.is_empty();
                    let warn_window = if is_ending && claude_banked_at_risk {
                        5
                    } else {
                        3
                    };
                    if (0..=warn_window).contains(&days) {
                        let key = format!(
                            "{}-{}-{}",
                            if is_ending { "sub-end" } else { "renewal" },
                            acc.id,
                            acc.next_renewal_iso.as_deref().unwrap_or("")
                        );
                        if self.should_fire(&key, now, 24).await {
                            if is_ending {
                                let detail = if claude_banked_at_risk {
                                    format!(
                                        "{} ({}) 구독이 {}일 뒤 종료됩니다. 남은 주간 쿼터와 미사용 리셋권 {}장이 종료 즉시 소멸하므로 지금 소진하세요!",
                                        acc.provider_name,
                                        acc.token_estimate.tier_label,
                                        days,
                                        acc.banked_resets.len()
                                    )
                                } else if acc.provider == crate::models::ProviderKind::Codex
                                    && !acc.banked_resets.is_empty()
                                {
                                    format!(
                                        "{} ({}) 구독이 {}일 뒤 종료됩니다. 남은 유료 주간 한도를 먼저 소진하세요 (보유 리셋권 {}장은 자체 만료 전 재구독 시 유지).",
                                        acc.provider_name,
                                        acc.token_estimate.tier_label,
                                        days,
                                        acc.banked_resets.len()
                                    )
                                } else {
                                    format!(
                                        "{} ({}) 구독이 {}일 뒤 자동 갱신 없이 종료됩니다. 종료 전 남은 유료 쿼터와 크레딧을 소진하세요.",
                                        acc.provider_name, acc.token_estimate.tier_label, days
                                    )
                                };
                                fired.push((
                                    format!("🔴 구독 종료 D-{} · {}", days, acc.label),
                                    detail,
                                ));
                            } else {
                                fired.push((
                                    format!("💳 재결제 D-{} · {}", days, acc.label),
                                    format!(
                                        "{} ({}) 구독이 {}일 뒤 갱신됩니다. 결제 전 잔여 쿼터를 확인하세요.",
                                        acc.provider_name, acc.token_estimate.tier_label, days
                                    ),
                                ));
                            }
                        }
                    }
                }
            }

            // 2b. Non-rollover monthly API credit perks expire at the billing date (D-3 ~ D-0).
            if settings.perk_credit_expiry {
                fired.extend(self.perk_credit_expiry_alerts(acc, now).await);
            }

            // 3b. Extra Credits / Extra Usage overage burn alert
            // Checks BOTH primary 5h AND 7d exhaustion (and uses provider-aware units: USD for Claude, credits for Codex!)
            if let Some(curr_cr) = acc.extra_credits_balance {
                let mut cr_guard = self.prev_extra_credits.lock().await;
                let prev_cr = cr_guard.insert(acc.id.clone(), curr_cr);
                drop(cr_guard);

                let primary_at_zero = acc.windows.iter().any(|w| {
                    (is_aggregate_weekly_window(w) || (!weekly_only && is_primary_5h_window(w)))
                        && w.remaining_percent.is_some_and(|r| r <= 1.0)
                });
                if let Some(prev) = prev_cr {
                    let burned = prev - curr_cr;
                    let is_claude_usd = acc.provider == crate::models::ProviderKind::Claude;
                    let threshold = if is_claude_usd { 0.50 } else { 10.0 };
                    let cooldown_hrs = if is_claude_usd { 1 } else { 2 };
                    if primary_at_zero && burned >= threshold {
                        let key = format!("extra-credits-burn-{}", acc.id);
                        if self.should_fire(&key, now, cooldown_hrs).await {
                            let (title, body) = if is_claude_usd {
                                (
                                    format!("💳 Extra Usage 과금 경고 · {}", acc.label),
                                    format!(
                                        "한도 0% 상태로 추가 과금 -${:.2} 차감 중 (잔여 ${:.2}) — 무료 리셋 전이라면 작업을 잠시 멈추세요!",
                                        burned, curr_cr
                                    ),
                                )
                            } else {
                                (
                                    format!("💳 Extra Credits 차감 경고 · {}", acc.label),
                                    format!(
                                        "한도 0% 상태로 추가 크레딧 -{:.0} cr 차감 중 (잔여 {:.0} cr) — 무료 리셋 전이라면 작업을 잠시 멈추세요!",
                                        burned, curr_cr
                                    ),
                                )
                            };
                            fired.push((title, body));
                        }
                    }
                }
            }

            // 3. 5h session recovery (from <=15% to >=95%, tracked per (account, window) so Antigravity dual-5h works!)
            if settings.session_recovery && acc.last_error.is_none() {
                for w in session_windows {
                    if let Some(curr) = w.remaining_percent {
                        let prev = self.prev_session.lock().await.insert((acc.id.clone(), w.id.clone()), curr);
                        if let Some(p) = prev {
                            if p <= 15.0 && curr >= 95.0 {
                                let key = format!("recovery-{}::{}", acc.id, w.id);
                                if self.should_fire(&key, now, 3).await {
                                    fired.push(self.quota_alert(acc.provider, (
                                        format!("✅ {} 복구 · {}", w.label, acc.label),
                                        format!(
                                            "{} {} 한도가 {:.0}%로 복구되었습니다.",
                                            acc.provider_name, w.label, curr
                                        ),
                                    )));
                                }
                            }
                        }
                    }
                }
            }
            // 3c. Early / unexpected weekly reset detection (local ground-truth global reset fallback
            //     when external X trackers lag behind or miss an unannounced reset).
            for w in acc.windows.iter().filter(|w| is_aggregate_weekly_window(w)) {
                let Some(curr) = w.remaining_percent else {
                    continue;
                };
                let map_key = format!("{}::{}", acc.id, w.id);
                let prev = {
                    let mut weekly_map = self.prev_weekly.lock().await;
                    weekly_map.insert(map_key, (curr, w.resets_at))
                };
                if settings.codex_reset_signal
                    && !banked_redeemed
                    && let Some((prev_rem, Some(prev_reset_at))) = prev
                {
                    let hrs_early = (prev_reset_at - now).num_hours();
                    if prev_rem <= 75.0
                        && curr >= 98.0
                        && (curr - prev_rem) >= 25.0
                        && hrs_early >= 2
                    {
                        let wl = w.label.to_ascii_lowercase();
                        let family = if wl.contains("3p")
                            || (acc.provider == ProviderKind::Antigravity
                                && wl.contains("claude"))
                        {
                            "3p"
                        } else {
                            "main"
                        };
                        let key = format!("early-global-reset-{:?}-{}", acc.provider, family);
                        if self.should_fire(&key, now, 6).await {
                            fired.push(self.quota_alert(acc.provider, (
                                format!(
                                    "🎉 {} 조기 주간 리셋 감지 (글로벌 리셋 추정)",
                                    acc.provider_name
                                ),
                                format!(
                                    "{} ({}) 한도가 예정 리셋보다 약 {}시간 일찍 {:.0}% → {:.0}%로 복구되었습니다!",
                                    acc.label, w.label, hrs_early, prev_rem, curr
                                ),
                            )));
                        }
                    }
                }
            }
        }

        // 4. Official Global Reset announcements (ALL 3 providers: Codex, Antigravity, Claude)
        //    — BOTH pre-announced upcoming resets AND immediate "resetting for everyone!" announcements,
        //    plus codex-reset.com high odds
        if settings.codex_reset_signal {
            for ur in &dashboard.news.upcoming_resets {
                let active_until = ur.end_at.or(ur.target_at);
                if ur.confidence >= 70 && active_until.is_some_and(|u| u > now) {
                    let key = format!("global-reset-{}", ur.id);
                    if self.should_fire(&key, now, 48).await {
                        let local_time = ur
                            .target_at
                            .map(|t| format_local_reset_ko_en(t, true))
                            .unwrap_or_else(|| "곧 예정".into());
                        if ur.target_at.is_some_and(|target| target > now) {
                            self.publish_quota(
                                Some(ur.provider),
                                "공식 글로벌 리셋 예고",
                                &format!("{} · {}", ur.provider.display_name(), local_time),
                            );
                        }
                        fired.push((
                            format!(
                                "🚨 {} 공식 글로벌 리셋 예고 ({})",
                                ur.provider.display_name(),
                                local_time
                            ),
                            format!(
                                "{} — \"{}\" · 리셋 전 남은 토큰을 지금 풀소진하세요!",
                                ur.author, ur.summary
                            ),
                        ));
                    }
                }
            }

            // 4b. Immediate / just-announced official global resets (e.g. Antigravity @_mohansolo
            //     "Resetting Gemini quota for everyone!", Codex "reset is done", Claude banked grant)
            let upcoming_status_ids: HashSet<String> = dashboard
                .news
                .upcoming_resets
                .iter()
                .filter_map(|ur| crate::news::canonical_status_id(ur.url.as_deref(), &ur.id))
                .collect();

            let mut immediate_candidates = Vec::new();
            for item in &dashboard.news.feed_items {
                if !crate::news::is_immediate_official_reset(item) {
                    continue;
                }
                let Some(prov) = item.provider else { continue };
                let Some(published_at) = item
                    .published_at
                    .as_deref()
                    .and_then(crate::news::parse_feed_timestamp)
                else {
                    continue;
                };
                let canon = crate::news::canonical_status_id(item.url.as_deref(), &item.id)
                    .unwrap_or_else(|| item.id.clone());
                if upcoming_status_ids.contains(&canon) {
                    continue;
                }
                let age_secs = (now - published_at).num_seconds();
                immediate_candidates.push((item, prov, canon, age_secs));
            }

            if !dashboard.news.feed_items.is_empty() {
                let mut seen_guard = self.seen_official_resets.lock().await;
                let is_cold_start = seen_guard.is_none();
                let seen = seen_guard.get_or_insert_with(HashSet::new);
                let mut to_notify = Vec::new();
                for (item, prov, canon, age_secs) in immediate_candidates {
                    if !seen.insert(canon.clone()) {
                        continue;
                    }
                    // On cold start, only alert for very fresh (<= 6h) official resets to avoid startup spam.
                    // While running, alert for any newly ingested official reset published within 48h (handles tracker lag).
                    let max_age_secs = if is_cold_start { 6 * 3600 } else { 48 * 3600 };
                    if (-300..=max_age_secs).contains(&age_secs) {
                        to_notify.push((item, prov, canon));
                    }
                }
                drop(seen_guard);

                for (item, prov, canon) in to_notify {
                    let key = format!("official-reset-{canon}");
                    if self.should_fire(&key, now, 72).await {
                        let lower = item.text.to_ascii_lowercase();
                        let is_banked = lower.contains("banked") || lower.contains("usable until");
                        let (title, body) = if is_banked {
                            (
                                format!("🎁 {} 공식 리셋권 공지", prov.display_name()),
                                format!("{} — \"{}\"", item.author, item.title),
                            )
                        } else {
                            (
                                format!("🎉 {} 공식 글로벌 리셋 발동!", prov.display_name()),
                                format!(
                                    "{} — \"{}\" · 쿼터가 초기화되었으니 새로고침 후 확인하세요.",
                                    item.author, item.title
                                ),
                            )
                        };
                        fired.push((title, body));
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
                        fired.push((
                            format!("📡 Codex 글로벌 리셋 확률 {}%", prob),
                            "codex-reset.com 24h 리셋 확률이 높습니다 — 남은 Codex 쿼터를 먼저 소진하세요.".into(),
                        ));
                    }
                }
            }
        }

        // 5. #1 Burn Priority shift alert (e.g., global reset announcement, urgent expiry, 5h bottleneck)
        if settings.priority_change {
            if let Some(top) = dashboard.recommendations.first() {
                let mut prev_guard = self.prev_top_rec.lock().await;
                let prev = prev_guard.clone();
                *prev_guard = Some((top.account_id.clone(), top.score));
                drop(prev_guard);

                if let Some((prev_id, prev_score)) = prev {
                    if prev_id != top.account_id
                        && top.score >= 45.0
                        && (top.urgency == "critical" || (top.score - prev_score).abs() >= 5.0)
                    {
                        let key = format!("priority-top-{}", top.account_id);
                        if self.should_fire(&key, now, 2).await {
                            self.publish_quota(
                                Some(top.provider),
                                "🔥 소진 1순위 변경",
                                &format!("{} · {}", top.provider_name, top.label),
                            );
                            fired.push((
                                format!(
                                    "🔥 소진 1순위 변경 → {} ({})",
                                    top.provider_name, top.tier_label
                                ),
                                format!("{} · {}", top.label, top.headline),
                            ));
                        }
                    }
                }
            }
        }

        // 6. AI Service Outage & Recovery alerts (OpenAI / Claude / Google)
        if settings.service_outage {
            let mut status_guard = self.prev_service_status.lock().await;
            for item in &dashboard.service_status {
                let curr = item.indicator.to_lowercase();
                if curr == "unknown" || curr.is_empty() {
                    continue;
                }
                let prev = status_guard.insert(item.name.clone(), curr.clone());
                let is_bad = matches!(curr.as_str(), "minor" | "major" | "critical");
                let was_bad = prev
                    .as_deref()
                    .is_some_and(|p| matches!(p, "minor" | "major" | "critical"));

                if is_bad && !was_bad {
                    // Alert on fresh degradation (or major/critical already active at startup)
                    let fire_now = prev.is_some() || matches!(curr.as_str(), "major" | "critical");
                    if fire_now {
                        drop(status_guard);
                        let key = format!("outage-{}-{}", item.name, curr);
                        if self.should_fire(&key, now, 4).await {
                            fired.push((
                                format!("⚠️ {} 서비스 장애 감지", item.name),
                                format!(
                                    "{} — 안정화될 때까지 다른 AI 계정을 먼저 사용하세요.",
                                    item.description
                                ),
                            ));
                        }
                        status_guard = self.prev_service_status.lock().await;
                    }
                } else if !is_bad && was_bad && curr == "none" {
                    drop(status_guard);
                    let key = format!("recovered-{}", item.name);
                    if self.should_fire(&key, now, 2).await {
                        fired.push((
                            format!("✅ {} 서비스 정상 복구", item.name),
                            "모든 시스템이 정상 작동 중입니다.".into(),
                        ));
                    }
                    status_guard = self.prev_service_status.lock().await;
                }
            }
        }

        fired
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
        upcoming_resets: &[UpcomingGlobalReset],
        settings: &NotificationSettings,
    ) -> Vec<String> {
        let now = Utc::now();
        let mut eval_settings = settings.clone();
        eval_settings.enabled = true;
        let (notifications, refresh_ids) = self
            .evaluate_reset_timers_at(accounts, upcoming_resets, &eval_settings, now)
            .await;
        if settings.enabled {
            for (title, body) in notifications {
                enqueue_notification(&title, &body, "open_dashboard");
            }
        }
        refresh_ids
    }

    async fn evaluate_reset_timers_at(
        &self,
        accounts: &[AccountRecord],
        upcoming_resets: &[UpcomingGlobalReset],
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
            let weekly_only = acc.is_weekly_only();

            for win in &acc.windows {
                let (Some(rem), Some(reset_at)) = (win.remaining_percent, win.resets_at) else {
                    continue;
                };
                let secs_left = (reset_at - now).num_seconds();
                let reset_clock = reset_at.with_timezone(&Local).format("%H:%M").to_string();
                let is_session = !weekly_only && is_primary_5h_window(win);
                let is_weekly = is_aggregate_weekly_window(win);
                if !is_session && !is_weekly {
                    continue;
                }
                // Quantize reset bucket (10m for 5h, 1h for 7d) so ±2s upstream clock jitter never re-fires alerts
                let reset_bucket = if is_session {
                    reset_at.timestamp() / 600
                } else {
                    reset_at.timestamp() / 3600
                };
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
                            acc.id, win.id, reset_bucket, milestone
                        );
                        if !self.should_fire(&key, now, 24).await {
                            continue;
                        }

                        if milestone == 0 {
                            // Suppress duplicate recovery alert on next API poll
                            let rec_key = format!("recovery-{}::{}", acc.id, win.id);
                            self.sent.lock().await.insert(rec_key, now);

                            fired.push(self.quota_alert(acc.provider, (
                                format!("✅ {} · {} 리셋 완료!", provider, win_short),
                                format!(
                                    "{} ({}) 한도가 초기화되었습니다. 지금 바로 작업을 재개하세요.",
                                    acc.label, win.label
                                ),
                            )));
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
                            fired.push(self.quota_alert(acc.provider, (
                                format!(
                                    "⏳ {} · {} {} 뒤 리셋{}",
                                    provider, win_short, label_time, suffix
                                ),
                                format!(
                                    "{} ({}) · {}에 초기화됩니다. (현재 {:.0}% 대기 중)",
                                    acc.label, win.label, reset_clock, rem
                                ),
                            )));
                        }
                    }
                }

                // ── Mode 2: Unused-quota evaporation warning (20% <= rem < 99%) ──
                if settings.unused_quota_warning && (20.0..99.0).contains(&rem) {
                    if is_session && in_countdown_window(secs_left, 60) {
                        let key = format!("evap-5h-{}-{}-{}-60", acc.id, win.id, reset_bucket);
                        if self.should_fire(&key, now, 24).await {
                            fired.push(self.quota_alert(acc.provider, (
                                format!(
                                    "🔥 {} · 5h 세션 잔여 {:.0}% 곧 초기화",
                                    provider, rem
                                ),
                                format!(
                                    "{} ({}) · 1시간 뒤({}) 리셋됩니다. 남는 한도를 지금 소진하세요.",
                                    acc.label, win.label, reset_clock
                                ),
                            )));
                        }
                    } else if is_weekly {
                        for (hrs, lo, hi, when_word) in [
                            (24u32, 84_600i64, 86_460i64, "24시간 뒤"),
                            (6u32, 20_700i64, 21_660i64, "6시간 뒤"),
                        ] {
                            if (lo..=hi).contains(&secs_left) {
                                let key = format!(
                                    "evap-7d-{}-{}-{}-{}",
                                    acc.id, win.id, reset_bucket, hrs
                                );
                                if self.should_fire(&key, now, 24).await {
                                    fired.push(self.quota_alert(acc.provider, (
                                        format!(
                                            "🔥 {} · 주간 잔여 {:.0}% · {} 증발",
                                            provider, rem, when_word
                                        ),
                                        format!(
                                            "{} ({}, {} 초기화) · 증발 전 남은 주간 한도를 우선 사용하세요.",
                                            acc.label, win.label, reset_clock
                                        ),
                                    )));
                                }
                            }
                        }
                    }
                }
            }
        }

        // ── Mode 3: 2-hour final reminder before an announced Official Global Reset ──
        if settings.codex_reset_signal {
            for ur in upcoming_resets {
                let Some(target) = ur.target_at else { continue };
                if ur.confidence < 70 {
                    continue;
                }
                let secs_left = (target - now).num_seconds();
                if (7_080..=7_260).contains(&secs_left) {
                    let key = format!("global-reset-2h-{}", ur.id);
                    if self.should_fire(&key, now, 24).await {
                        let local_time = format_local_reset_ko_en(target, true);
                        fired.push(self.quota_alert(ur.provider, (
                            format!(
                                "⏰ 2시간 뒤 {} 공식 글로벌 리셋!",
                                ur.provider.display_name()
                            ),
                            format!(
                                "{}에 무료 초기화됩니다 — 남은 토큰을 마지막으로 풀소진하세요!",
                                local_time
                            ),
                        )));
                    }
                }
            }
        }

        (fired, refresh_ids)
    }

    /// D-3 ~ D-0 reminders for monthly API credit perks that do not roll over
    /// (OpenAI/Claude API credits). Google's 12-month stacking grants are skipped.
    async fn perk_credit_expiry_alerts(
        &self,
        acc: &PublicAccount,
        now: DateTime<Utc>,
    ) -> Vec<(String, String)> {
        let (Some(date), Some(days)) = (
            acc.next_renewal_iso.as_deref().map(str::trim).filter(|d| !d.is_empty()),
            acc.renewal_days_left,
        ) else {
            return Vec::new();
        };
        if !(0..=3).contains(&days) {
            return Vec::new();
        }
        let shown_date = date.get(..10).unwrap_or(date);
        let when = if days == 0 { "오늘".to_owned() } else { format!("D-{days}") };
        // Account labels may default to an email address; never surface it raw.
        let who = format!(
            "{} ({})",
            crate::harness::mobile_alerts::public_text(&acc.label),
            acc.token_estimate.tier_label
        );

        let mut out = Vec::new();
        for item in acc.perks.items.iter().filter(|item| {
            item.resets_monthly
                && item.category == "api_credits"
                && item.availability != "unavailable_in_region"
        }) {
            let state = if item.claimed { "claimed" } else { "unclaimed" };
            let key = format!("perk-credit-{}-{}-{}-{}", acc.id, item.id, state, date);
            if !self.should_fire(&key, now, 24).await {
                continue;
            }
            let usd = item.estimated_monthly_usd;
            let (title, body) = if item.claimed {
                let amount = usd.map(|v| format!(" ${v:.0}")).unwrap_or_default();
                let detail = match usd {
                    Some(v) => format!("이번 달 미사용 API 크레딧(${v:.0})은"),
                    None => "이번 달 미사용 팀 공유(풀) API 크레딧 잔액은".to_owned(),
                };
                (
                    format!("🎁 {} 월간 API 크레딧{} 소멸 {}", acc.provider_name, amount, when),
                    format!(
                        "{who} — {detail} 이월되지 않고 결제일({shown_date})에 소멸됩니다. 그 전에 소진하세요."
                    ),
                )
            } else {
                let amount = usd.map(|v| format!("(${v:.0}/월)")).unwrap_or_default();
                (
                    format!("🎁 {} 월간 API 크레딧 미연동 ({})", acc.provider_name, when),
                    format!(
                        "{who} — 매달 자동 지급되는 API 크레딧{amount}이 아직 1회 연동 전입니다. 결제일({shown_date}) 전 연동하면 매달 자동 적립됩니다."
                    ),
                )
            };
            out.push(self.quota_alert(acc.provider, (title, body)));
        }
        out
    }

    async fn should_fire(&self, key: &str, now: DateTime<Utc>, cooldown_hours: i64) -> bool {
        let mut guard = self.sent.lock().await;
        // Periodically prune stale dedup entries older than 72h to bound memory
        if guard.len() > 256 {
            guard.retain(|_, ts| (now - *ts).num_hours() < 72);
        }
        if let Some(last) = guard.get(key) {
            if (now - *last).num_hours() < cooldown_hours {
                return false;
            }
        }
        guard.insert(key.to_owned(), now);
        true
    }
}

fn in_countdown_window(secs_left: i64, milestone_mins: u32) -> bool {
    match milestone_mins {
        60 => (3_480..=3_615).contains(&secs_left),
        30 => (1_680..=1_815).contains(&secs_left),
        15 => (810..=915).contains(&secs_left),
        5 => (240..=315).contains(&secs_left),
        1 => (20..=75).contains(&secs_left),
        // Fire 0m completion ONLY at or after resets_at (never 15s early while upstream is still 0%!)
        0 => (-120..=0).contains(&secs_left),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AccountSource, BillingInfo, ProviderKind, QuotaWindow};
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
            preferred_browser: None,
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
            claimed_perks: vec![],
        }
    }

    #[tokio::test]
    async fn notifies_claude_subscription_end_and_forfeited_banked_resets_at_d5() {
        let notifier = Notifier::new();
        let settings = NotificationSettings::default();
        let mut dash = subscription_dashboard(ProviderKind::Claude, 5);
        let now = dash.generated_at;

        dash.accounts[0].renewal_days_left = Some(6);
        let early = notifier.evaluate_at(&dash, &settings, now - Duration::days(1)).await;
        assert!(early.is_empty(), "{early:?}");
        dash.accounts[0].renewal_days_left = Some(5);
        let alerts = notifier.evaluate_at(&dash, &settings, now).await;
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        assert!(alerts[0].0.contains("구독 종료 D-5"));
        assert!(alerts[0].1.contains("리셋권 1장이 종료 즉시 소멸"));
        assert!(notifier.evaluate_at(&dash, &settings, now).await.is_empty());
    }

    #[tokio::test]
    async fn notifies_codex_subscription_end_noting_surviving_banked_resets() {
        let notifier = Notifier::new();
        let settings = NotificationSettings::default();
        let mut dash = subscription_dashboard(ProviderKind::Codex, 3);
        let now = dash.generated_at;

        dash.accounts[0].renewal_days_left = Some(4);
        let early = notifier.evaluate_at(&dash, &settings, now - Duration::days(1)).await;
        assert!(early.is_empty(), "{early:?}");
        dash.accounts[0].renewal_days_left = Some(3);
        dash.accounts[0].billing.auto_renew = true;
        let renewal = notifier.evaluate_at(&dash, &settings, now).await;
        assert_eq!(renewal.len(), 1, "{renewal:?}");
        assert!(renewal[0].0.contains("재결제 D-3"));

        dash.accounts[0].billing.auto_renew = false;
        let alerts = notifier.evaluate_at(&dash, &settings, now).await;
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        assert!(alerts[0].0.contains("구독 종료 D-3"));
        assert!(alerts[0].1.contains("리셋권 1장은 자체 만료 전 재구독 시 유지"));
        assert!(notifier.evaluate_at(&dash, &settings, now).await.is_empty());
    }

    #[tokio::test]
    async fn notifies_24h_forced_cutoff_for_claude_banked_reset() {
        let notifier = Notifier::new();
        let settings = NotificationSettings {
            renewal_d3: false,
            perk_credit_expiry: false,
            ..Default::default()
        };
        let mut dash = subscription_dashboard(ProviderKind::Claude, 1);
        let now = dash.generated_at;
        let acc = &mut dash.accounts[0];
        let mut ordinary = acc.banked_resets[0].clone();
        ordinary.id = "ordinary".into();
        ordinary.expires_at = Some(now + Duration::hours(1));
        ordinary.effective_expires_at = None;
        ordinary.cutoff_by_subscription = None;
        acc.banked_resets.push(ordinary);
        acc.earliest_banked_expiry_hours = Some(1.0);

        let early = notifier.evaluate_at(&dash, &settings, now - Duration::seconds(1)).await;
        assert_eq!(early.len(), 1, "{early:?}");
        assert!(early[0].0.contains("리셋권 24시간 내 만료"));
        assert!(early[0].1.contains("약 1시간"));

        let alerts = notifier.evaluate_at(&dash, &settings, now).await;
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        assert!(alerts[0].0.contains("구독 종료로 리셋권 24시간 내 소멸"));
        assert!(alerts[0].1.contains("약 24시간") && alerts[0].1.contains("강제 소멸"));
        assert!(notifier.evaluate_at(&dash, &settings, now).await.is_empty());
    }

    fn subscription_dashboard(provider: ProviderKind, days_left: i64) -> DashboardResponse {
        use crate::models::{BankedResetCredit, NewsSnapshot, PersistedStore};

        let now = DateTime::UNIX_EPOCH;
        let end = now + Duration::days(days_left);
        let expiry = now + Duration::days(30);
        let cutoff = provider == ProviderKind::Claude;
        let effective = if cutoff { end } else { expiry };
        let mut record = make_acc(50.0, 604_800, "Weekly (7d)", 604_800);
        record.provider = provider;
        record.billing.auto_renew = false;
        let store = PersistedStore {
            accounts: vec![record],
            ..Default::default()
        };
        let mut dash = crate::advisor::build_dashboard(&store, NewsSnapshot::default(), "ko");
        dash.generated_at = now;
        let acc = &mut dash.accounts[0];
        acc.renewal_days_left = Some(days_left);
        acc.next_renewal_iso = Some(end.date_naive().to_string());
        acc.earliest_banked_expiry_hours = Some((effective - now).num_hours() as f64);
        acc.banked_resets.push(BankedResetCredit {
            id: "reset".into(),
            label: "Test reset".into(),
            source: "manual".into(),
            expires_at: Some(expiry),
            effective_expires_at: Some(effective),
            cutoff_by_subscription: Some(cutoff),
            grant_id: None,
            survival_policy: None,
            usable_now: None,
            use_requires_limit: None,
            clears: vec![],
        });
        dash
    }

    /// Synthetic auto-renewing account whose perks are resolved in-memory (US market).
    fn perk_dashboard(
        provider: ProviderKind,
        plan: &str,
        renewal: DateTime<Utc>,
        now: DateTime<Utc>,
        claimed: &[&str],
    ) -> DashboardResponse {
        use crate::models::{NewsSnapshot, PersistedStore};

        let mut record = make_acc(50.0, 604_800, "Weekly (7d)", 604_800);
        record.id = "perk-acc".into();
        record.label = "perk-fixture@example.invalid".into();
        record.provider = provider;
        record.plan = Some(plan.into());
        record.billing.auto_renew = true;
        record.billing.country = Some("US".into());
        record.claimed_perks = claimed.iter().map(|s| (*s).to_owned()).collect();
        let perks = crate::perks::resolve_account_perks(&record, Some("US"), None, None, true);
        let store = PersistedStore {
            accounts: vec![record],
            ..Default::default()
        };
        let mut dash = crate::advisor::build_dashboard(&store, NewsSnapshot::default(), "ko");
        dash.generated_at = now;
        set_renewal(&mut dash, renewal, now);
        dash.accounts[0].perks = perks;
        dash
    }

    fn set_renewal(dash: &mut DashboardResponse, renewal: DateTime<Utc>, now: DateTime<Utc>) {
        let acc = &mut dash.accounts[0];
        acc.next_renewal_iso = Some(renewal.date_naive().to_string());
        acc.renewal_days_left = Some((renewal.date_naive() - now.date_naive()).num_days());
    }

    fn perk_alerts(alerts: &[(String, String)]) -> Vec<&(String, String)> {
        alerts.iter().filter(|(t, _)| t.starts_with("🎁 ") && t.contains("API 크레딧")).collect()
    }

    #[tokio::test]
    async fn perk_credit_expiry_fires_at_d3_through_d0_and_dedups_per_cycle() {
        let notifier = Notifier::new();
        let settings = NotificationSettings::default();
        let renewal = DateTime::UNIX_EPOCH + Duration::days(40);
        let d = |n: i64| renewal - Duration::days(n);

        // D-4: excluded entirely (neither renewal nor perk alert).
        let dash = perk_dashboard(
            ProviderKind::Codex,
            "Pro 200",
            renewal,
            d(4),
            &["openai_api_credits"],
        );
        let early = notifier.evaluate_at(&dash, &settings, d(4)).await;
        assert!(perk_alerts(&early).is_empty(), "{early:?}");

        // D-3: one perk alert, separate from the 재결제 D-3 renewal alert.
        let mut dash = perk_dashboard(
            ProviderKind::Codex,
            "Pro 200",
            renewal,
            d(3),
            &["openai_api_credits"],
        );
        let alerts = notifier.evaluate_at(&dash, &settings, d(3)).await;
        assert_eq!(alerts.len(), 2, "{alerts:?}");
        assert!(alerts.iter().any(|(t, _)| t.contains("재결제 D-3")));
        let perk = perk_alerts(&alerts);
        assert_eq!(perk.len(), 1, "{alerts:?}");
        let (title, body) = perk[0];
        assert!(title.contains("월간 API 크레딧 $200 소멸 D-3"), "{title}");
        assert!(body.contains("미사용 API 크레딧($200)은 이월되지 않고"), "{body}");
        assert!(body.contains(&renewal.date_naive().to_string()), "{body}");
        for text in [title, body] {
            assert!(!text.contains("perk-fixture@example.invalid"), "{text}");
        }

        // Same instant and +12h: deduped by the 24h cooldown.
        assert!(perk_alerts(&notifier.evaluate_at(&dash, &settings, d(3)).await).is_empty());
        let later = d(3) + Duration::hours(12);
        assert!(perk_alerts(&notifier.evaluate_at(&dash, &settings, later).await).is_empty());

        // D-0 (24h+ later, same cycle) reminds once more as "오늘".
        set_renewal(&mut dash, renewal, d(0));
        let today = notifier.evaluate_at(&dash, &settings, d(0)).await;
        let perk = perk_alerts(&today);
        assert_eq!(perk.len(), 1, "{today:?}");
        assert!(perk[0].0.ends_with("소멸 오늘"), "{:?}", perk[0]);

        // Past renewal date: never fires.
        dash.accounts[0].renewal_days_left = Some(-1);
        let past = notifier.evaluate_at(&dash, &settings, d(-1) + Duration::days(2)).await;
        assert!(perk_alerts(&past).is_empty(), "{past:?}");

        // Next billing cycle (renewal advanced a month) at D-3 fires again.
        let next = renewal + Duration::days(30);
        set_renewal(&mut dash, next, next - Duration::days(3));
        let again = notifier.evaluate_at(&dash, &settings, next - Duration::days(3)).await;
        assert_eq!(perk_alerts(&again).len(), 1, "{again:?}");
    }

    #[tokio::test]
    async fn perk_credit_expiry_nudges_unclaimed_and_handles_pooled_credits() {
        let settings = NotificationSettings {
            renewal_d3: false,
            ..Default::default()
        };
        let renewal = DateTime::UNIX_EPOCH + Duration::days(40);
        let now = renewal - Duration::days(3);

        let notifier = Notifier::new();
        let dash = perk_dashboard(ProviderKind::Claude, "Max 5x", renewal, now, &[]);
        let alerts = notifier.evaluate_at(&dash, &settings, now).await;
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        let (title, body) = &alerts[0];
        assert!(title.contains("Claude 월간 API 크레딧 미연동 (D-3)"), "{title}");
        assert!(body.contains("API 크레딧($100/월)이 아직 1회 연동 전입니다"), "{body}");
        assert!(body.contains("전 연동하면 매달 자동 적립됩니다"), "{body}");

        let notifier = Notifier::new();
        let dash =
            perk_dashboard(ProviderKind::Claude, "Team", renewal, now, &["claude_api_credits"]);
        let alerts = notifier.evaluate_at(&dash, &settings, now).await;
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        assert!(alerts[0].0.contains("월간 API 크레딧 소멸 D-3"), "{:?}", alerts[0]);
        assert!(alerts[0].1.contains("팀 공유(풀) API 크레딧"), "{:?}", alerts[0]);
        assert!(!alerts[0].0.contains('$') && !alerts[0].1.contains("크레딧($"), "{:?}", alerts[0]);
    }

    #[tokio::test]
    async fn perk_credit_expiry_respects_setting_rollover_and_region() {
        let renewal = DateTime::UNIX_EPOCH + Duration::days(40);
        let now = renewal - Duration::days(3);

        // Setting disabled: renewal D-3 still fires, perk reminder does not.
        let notifier = Notifier::new();
        let settings = NotificationSettings {
            perk_credit_expiry: false,
            ..Default::default()
        };
        let dash = perk_dashboard(
            ProviderKind::Codex,
            "Pro 200",
            renewal,
            now,
            &["openai_api_credits"],
        );
        let alerts = notifier.evaluate_at(&dash, &settings, now).await;
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        assert!(alerts[0].0.contains("재결제 D-3"));

        // Google Ultra API credits stack for 12 months (resets_monthly == false): no alert.
        let settings = NotificationSettings::default();
        let notifier = Notifier::new();
        let dash = perk_dashboard(
            ProviderKind::Antigravity,
            "Ultra 20x",
            renewal,
            now,
            &["google_api_credits"],
        );
        let google = dash.accounts[0]
            .perks
            .items
            .iter()
            .find(|p| p.id == "google_api_credits")
            .expect("Ultra exposes google_api_credits");
        assert!(!google.resets_monthly);
        let alerts = notifier.evaluate_at(&dash, &settings, now).await;
        assert!(perk_alerts(&alerts).is_empty(), "{alerts:?}");

        // Region-unavailable monthly credits: no alert.
        let notifier = Notifier::new();
        let mut dash = perk_dashboard(
            ProviderKind::Codex,
            "Pro 200",
            renewal,
            now,
            &["openai_api_credits"],
        );
        for item in &mut dash.accounts[0].perks.items {
            if item.id == "openai_api_credits" {
                item.availability = "unavailable_in_region".into();
            }
        }
        let alerts = notifier.evaluate_at(&dash, &settings, now).await;
        assert!(perk_alerts(&alerts).is_empty(), "{alerts:?}");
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
            .evaluate_reset_timers_at(&[acc.clone()], &[], &settings, base + Duration::seconds(2700))
            .await;
        assert_eq!(f15.len(), 1);
        assert!(f15[0].0.contains("15분"));
        assert!(r15.is_empty());

        // Repeat 15s later -> deduped, 0 alerts
        let (f15_dup, _) = notifier
            .evaluate_reset_timers_at(&[acc.clone()], &[], &settings, base + Duration::seconds(2715))
            .await;
        assert!(f15_dup.is_empty());

        // 5m left -> 5m alert
        let (f5, _) = notifier
            .evaluate_reset_timers_at(&[acc.clone()], &[], &settings, base + Duration::seconds(3300))
            .await;
        assert_eq!(f5.len(), 1);
        assert!(f5[0].0.contains("5분"));

        // 1m left -> 1m alert
        let (f1, _) = notifier
            .evaluate_reset_timers_at(&[acc.clone()], &[], &settings, base + Duration::seconds(3540))
            .await;
        assert_eq!(f1.len(), 1);
        assert!(f1[0].0.contains("1분"));

        // 0m (completed) -> completion alert + triggers single refresh
        let (f0, r0) = notifier
            .evaluate_reset_timers_at(&[acc], &[], &settings, base + Duration::seconds(3602))
            .await;
        assert_eq!(f0.len(), 1);
        assert!(f0[0].0.contains("리셋 완료"));
        assert_eq!(r0, vec!["acc-1".to_string()]);
        let alerts = notifier.mobile.recent_alerts(32);
        assert_eq!(alerts.len(), 4);
        assert!(alerts.iter().all(|alert| alert.category == MobileAlertCategory::QuotaReset
            && alert.target == MobileAlertTarget::Quotas && !alert.body.contains("@example.com")));
        assert_eq!(alerts[3].title, f0[0].0);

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
            .evaluate_reset_timers_at(&[acc.clone()], &[], &settings, base)
            .await;
        assert_eq!(f60.len(), 1);
        assert!(f60[0].0.contains("55%"));

        // At 15m / 5m / 1m left -> NO spam when quota is still available!
        for offset in [2700, 3300, 3540] {
            let (f, _) = notifier
                .evaluate_reset_timers_at(&[acc.clone()], &[], &settings, base + Duration::seconds(offset))
                .await;
            assert!(f.is_empty(), "Unexpected alert at offset {offset}: {:?}", f);
        }

        // Untouched 100% session -> NO alert even at 1h
        let mut idle = make_acc(100.0, 18_000, "Session (5h)", 3600);
        idle.id = "acc-idle".into();
        idle.windows[0].resets_at = Some(base + Duration::seconds(3600));
        let (f_idle, _) = notifier
            .evaluate_reset_timers_at(&[idle], &[], &settings, base)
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
            .evaluate_reset_timers_at(&[acc.clone()], &[], &settings, base)
            .await;
        assert_eq!(f24.len(), 1);
        assert!(f24[0].0.contains("24시간"));

        let (f6, _) = notifier
            .evaluate_reset_timers_at(
                &[acc],
                &[],
                &settings,
                base + Duration::seconds(86_400 - 21_600),
            )
            .await;
        assert_eq!(f6.len(), 1);
        assert!(f6[0].0.contains("6시간"));
    }

    #[tokio::test]
    async fn fires_alerts_on_priority_shift_outage_recovery_and_global_reset_2h_reminder() {
        use crate::advisor;
        use crate::models::{NewsSnapshot, PersistedStore, ServiceStatusItem};

        let notifier = Notifier::new();
        let settings = NotificationSettings::default();
        let base = Utc::now();

        let mut store = PersistedStore::default();
        let mut claude = make_acc(60.0, 604_800, "Weekly (7d)", 20 * 3600);
        claude.id = "claude-1".into();
        claude.provider = ProviderKind::Claude;
        claude.label = "claude@example.com".into();

        let mut codex = make_acc(80.0, 604_800, "Weekly (7d)", 5 * 86_400);
        codex.id = "codex-1".into();
        codex.provider = ProviderKind::Codex;
        codex.label = "codex@example.com".into();
        codex.plan = Some("Pro".into());

        store.accounts = vec![claude, codex];

        // Baseline run: Claude is #1, all services healthy -> 0 alerts
        let mut dash1 = advisor::build_dashboard(&store, NewsSnapshot::default(), "ko");
        dash1.service_status = vec![ServiceStatusItem {
            provider: ProviderKind::Claude,
            name: "Claude".into(),
            indicator: "none".into(),
            description: "All Systems Operational".into(),
            url: "https://status.claude.com".into(),
            updated_at: base,
        }];
        let a1 = notifier.evaluate_at(&dash1, &settings, base).await;
        assert!(a1.is_empty(), "Baseline should not spam: {:?}", a1);

        // Now official Codex global reset arrives + Claude has a minor outage!
        let mut news = NewsSnapshot::default();
        news.upcoming_resets.push(UpcomingGlobalReset {
            id: "sig-codex-test".into(),
            provider: ProviderKind::Codex,
            author: "Tibo (@thsottiaux)".into(),
            summary: "Global reset tomorrow around 4pm PST".into(),
            url: None,
            target_at: Some(base + Duration::hours(10)),
            end_at: Some(base + Duration::hours(12)),
            announced_at: Some(base),
            confidence: 93,
            signal_type: "dated_commitment".into(),
        });
        let mut dash2 = advisor::build_dashboard(&store, news.clone(), "ko");
        dash2.service_status = vec![ServiceStatusItem {
            provider: ProviderKind::Claude,
            name: "Claude".into(),
            indicator: "minor".into(),
            description: "Elevated errors".into(),
            url: "https://status.claude.com".into(),
            updated_at: base + Duration::minutes(10),
        }];
        let a2 = notifier
            .evaluate_at(&dash2, &settings, base + Duration::minutes(10))
            .await;
        assert!(
            a2.iter().any(|(t, _)| t.contains("공식 글로벌 리셋 예고")),
            "Expected global reset alert: {:?}",
            a2
        );
        assert!(
            a2.iter().any(|(t, _)| t.contains("소진 1순위 변경")),
            "Expected #1 priority shift alert: {:?}",
            a2
        );
        assert!(
            a2.iter().any(|(t, _)| t.contains("서비스 장애 감지")),
            "Expected service outage alert: {:?}",
            a2
        );

        let mobile = notifier.mobile.recent_alerts(32);
        assert_eq!(mobile.len(), 2);
        assert!(
            mobile
                .iter()
                .all(|a| a.category == MobileAlertCategory::QuotaReset)
        );
        assert!(mobile.iter().any(|a| a.title.contains("1순위")));
        assert!(mobile.iter().any(|a| a.title.contains("공식 글로벌 리셋")));
        assert!(
            !serde_json::to_string(&mobile)
                .unwrap()
                .contains("Global reset tomorrow")
        );

        // Claude recovers -> recovery alert fires
        let mut dash3 = advisor::build_dashboard(&store, news.clone(), "ko");
        dash3.service_status = vec![ServiceStatusItem {
            provider: ProviderKind::Claude,
            name: "Claude".into(),
            indicator: "none".into(),
            description: "All Systems Operational".into(),
            url: "https://status.claude.com".into(),
            updated_at: base + Duration::minutes(25),
        }];
        let a3 = notifier
            .evaluate_at(&dash3, &settings, base + Duration::minutes(25))
            .await;
        assert!(
            a3.iter().any(|(t, _)| t.contains("서비스 정상 복구")),
            "Expected service recovery alert: {:?}",
            a3
        );

        assert_eq!(notifier.mobile.recent_alerts(32), mobile);
        // 2 hours before global reset -> final 2h reminder fires via lightweight timer!
        let (f2h, _) = notifier
            .evaluate_reset_timers_at(
                &store.accounts,
                &news.upcoming_resets,
                &settings,
                base + Duration::hours(8),
            )
            .await;
        assert!(
            f2h.iter().any(|(t, _)| t.contains("2시간 뒤") && t.contains("공식 글로벌 리셋")),
            "Expected 2h global reset reminder: {:?}",
            f2h
        );
    }

    #[tokio::test]
    async fn claude_extra_usage_fires_usd_alert_on_5h_exhaustion_and_0m_never_fires_early() {
        use crate::advisor;
        use crate::models::{NewsSnapshot, PersistedStore};

        let notifier = Notifier::new();
        let settings = NotificationSettings::default();
        let base = Utc::now();

        // 1. 0m reset completion must NOT fire 10 seconds BEFORE resets_at
        let mut acc_wait = make_acc(0.0, 18_000, "Session (5h)", 10);
        acc_wait.windows[0].resets_at = Some(base + Duration::seconds(10));
        let (early_alerts, early_refresh) = notifier
            .evaluate_reset_timers_at(&[acc_wait], &[], &settings, base)
            .await;
        assert!(
            !early_alerts.iter().any(|(t, _)| t.contains("리셋 완료")),
            "0m completion fired prematurely before resets_at: {:?}",
            early_alerts
        );
        assert!(early_refresh.is_empty());

        // 2. Claude Extra Usage ($0.75 USD burned while 5h session is at 0%) MUST trigger USD warning
        let mut claude = make_acc(0.0, 18_000, "Session (5h)", 3600);
        claude.id = "claude-usd".into();
        claude.provider = ProviderKind::Claude;
        claude.extra_credits_balance = Some(50.0);

        let mut store = PersistedStore::default();
        store.accounts = vec![claude.clone()];
        let dash1 = advisor::build_dashboard(&store, NewsSnapshot::default(), "ko");
        let _ = notifier.evaluate_at(&dash1, &settings, base).await;

        store.accounts[0].extra_credits_balance = Some(49.25); // -$0.75 USD
        let dash2 = advisor::build_dashboard(&store, NewsSnapshot::default(), "ko");
        let a2 = notifier
            .evaluate_at(&dash2, &settings, base + Duration::minutes(5))
            .await;
        assert!(
            a2.iter().any(|(t, b)| t.contains("Extra Usage") && b.contains("-$0.75")),
            "Expected Claude USD extra usage warning for -$0.75 burn, got: {:?}",
            a2
        );
    }

    #[tokio::test]
    async fn successful_sync_prunes_disappearing_session_baselines() {
        use crate::models::{NewsSnapshot, PersistedStore};

        let now = Utc::now();
        let settings = NotificationSettings::default();
        for next_plan in ["Ultra", "Max 5x"] {
            let notifier = Notifier::new();
            let mut acc = make_acc(10.0, 18_000, "Session (5h)", 3600);
            acc.windows[0].id = "five_hour".into();
            let mut store = PersistedStore { accounts: vec![acc], ..Default::default() };
            let dashboard = |s: &PersistedStore| crate::advisor::build_dashboard(s, NewsSnapshot::default(), "ko");
            notifier.evaluate_at(&dashboard(&store), &settings, now).await;
            let key = ("acc-1".into(), "five_hour".into());
            assert_eq!(notifier.prev_session.lock().await.get(&key), Some(&10.0));

            let mut session = store.accounts[0].windows.pop().unwrap();
            store.accounts[0].windows = make_acc(96.0, 604_800, "Weekly (7d)", 604_800).windows;
            store.accounts[0].plan = Some(next_plan.into());
            store.accounts[0].last_error = Some("fixture sync failed".into());
            notifier.evaluate_at(&dashboard(&store), &settings, now).await;
            assert_eq!(notifier.prev_session.lock().await.get(&key), Some(&10.0));

            store.accounts[0].last_error = None;
            let dash = dashboard(&store);
            let mode = if next_plan == "Ultra" { Session5hMode::WeeklyOnly } else { Session5hMode::Capped };
            assert_eq!(dash.accounts[0].session_5h_mode, Some(mode));
            let alerts = notifier.evaluate_at(&dash, &settings, now).await;
            assert!(!alerts.iter().any(|(title, _)| title.contains("복구")));
            assert!(!notifier.prev_session.lock().await.contains_key(&key));

            session.remaining_percent = Some(100.0);
            session.used_percent = Some(0.0);
            store.accounts[0].windows.push(session);
            let alerts = notifier.evaluate_at(&dashboard(&store), &settings, now).await;
            assert!(!alerts.iter().any(|(title, _)| title.contains("복구")));
            assert_eq!(notifier.prev_session.lock().await.get(&key), Some(&100.0));
        }
    }

    #[tokio::test]
    async fn ultra_extra_usage_requires_aggregate_weekly_exhaustion() {
        use crate::models::{NewsSnapshot, PersistedStore};

        let now = Utc::now();
        let settings = NotificationSettings::default();
        for (weekly, should_alert) in [(0.0, true), (96.0, false)] {
            let notifier = Notifier::new();
            let mut acc = make_acc(weekly, 604_800, "Weekly (7d)", 604_800);
            acc.plan = Some("Ultra".into());
            acc.windows[0].id = "seven_day".into();
            acc.windows.insert(0, QuotaWindow {
                id: "seven_day_sonnet".into(),
                label: "Sonnet Weekly".into(),
                remaining_percent: Some(0.0),
                used_percent: Some(100.0),
                ..acc.windows[0].clone()
            });
            acc.extra_credits_balance = Some(50.0);
            let store = PersistedStore { accounts: vec![acc], ..Default::default() };
            let mut dash = crate::advisor::build_dashboard(&store, NewsSnapshot::default(), "ko");
            assert_eq!(dash.accounts[0].session_5h_mode, Some(Session5hMode::WeeklyOnly));
            notifier.evaluate_at(&dash, &settings, now).await;
            dash.accounts[0].extra_credits_balance = Some(49.25);
            let alerts = notifier.evaluate_at(&dash, &settings, now + Duration::minutes(5)).await;
            let extra: Vec<_> = alerts.iter().filter(|(title, _)| title.contains("Extra Usage")).collect();
            if should_alert {
                assert_eq!(extra.len(), 1);
                assert!(extra[0].1.contains("-$0.75"));
            } else {
                assert!(extra.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn remote_alerts_exclude_forecasts_and_announcements_without_a_reset_time() {
        use crate::models::{NewsSnapshot, PersistedStore};

        let notifier = Notifier::new();
        let now = Utc::now();
        let news: NewsSnapshot = serde_json::from_value(serde_json::json!({
            "feed_items": [],
            "codex_forecast": {"prob_24h": 80},
            "upcoming_resets": [{
                "id": "undated", "provider": "codex", "author": "fixture",
                "summary": "news-only-copy", "end_at": now + Duration::days(1),
                "confidence": 90, "signal_type": "fixture"
            }]
        })).unwrap();
        let dashboard = crate::advisor::build_dashboard(&PersistedStore::default(), news, "ko");
        let desktop = notifier.evaluate_at(&dashboard, &NotificationSettings::default(), now).await;
        assert_eq!(desktop.len(), 2);
        assert!(notifier.mobile.recent_alerts(32).is_empty());
    }

    #[tokio::test]
    async fn alerts_once_for_immediate_official_global_reset_without_startup_spam() {
        use crate::advisor;
        use crate::models::{NewsFeedItem, NewsSnapshot, PersistedStore};

        let notifier = Notifier::new();
        let settings = NotificationSettings::default();
        let base = DateTime::parse_from_rfc3339("2026-12-06T00:35:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let store = PersistedStore::default();

        // Cold start: one stale Dec 1 reset (5d old) + one fresh Dec 5/6 Antigravity reset (2.5h old)
        // + one Claude policy note -> ONLY the fresh Antigravity reset must fire!
        let news1 = NewsSnapshot {
            feed_items: vec![
                NewsFeedItem {
                    id: "claudereset-gemini-2129336314948681895".into(),
                    source: "claude-resets.com".into(),
                    provider: Some(ProviderKind::Antigravity),
                    author: "Varun Mohan (@_mohansolo)".into(),
                    title: "Antigravity is growing quickly, just hit 5 million weekly active users 🚀 Reset…".into(),
                    text: "Antigravity is growing quickly, just hit 5 million weekly active users 🚀 Resetting Gemini quota for everyone!".into(),
                    url: Some("https://x.com/_mohansolo/status/2129336314948681895".into()),
                    published_at: Some("2026-12-05T22:05:13Z".into()),
                    kind: "official".into(),
                    is_reset_signal: true,
                },
                NewsFeedItem {
                    id: "geminireset-2127648858826223888".into(),
                    source: "geminireset.app".into(),
                    provider: Some(ProviderKind::Antigravity),
                    author: "Varun Mohan (@_mohansolo)".into(),
                    title: "Antigravity Global Gemini Quota Reset".into(),
                    text: "Resetting Gemini quota on AGY for all users.".into(),
                    url: Some("https://x.com/_mohansolo/status/2127648858826223888".into()),
                    published_at: Some("2026-12-01T06:19:52Z".into()),
                    kind: "official".into(),
                    is_reset_signal: true,
                },
                NewsFeedItem {
                    id: "claudereset-claude-policy-1".into(),
                    source: "claude-resets.com".into(),
                    provider: Some(ProviderKind::Claude),
                    author: "Claude (@ClaudeDevs)".into(),
                    title: "Policy update about reset schedule".into(),
                    text: "Policy update about reset schedule".into(),
                    url: None,
                    published_at: Some("2026-12-06T00:10:00Z".into()),
                    kind: "policy".into(),
                    is_reset_signal: true,
                },
            ],
            ..Default::default()
        };

        let dash1 = advisor::build_dashboard(&store, news1.clone(), "ko");
        let a1 = notifier.evaluate_at(&dash1, &settings, base).await;
        assert_eq!(a1.len(), 1, "Only fresh immediate reset should fire: {:?}", a1);
        assert!(a1[0].0.contains("Antigravity") && a1[0].0.contains("공식 글로벌 리셋 발동"));

        assert!(notifier.mobile.recent_alerts(32).is_empty());
        // Second poll: geminireset.app catches up with the SAME tweet ID -> MUST NOT double-fire!
        let mut news2 = news1.clone();
        news2.feed_items[0].id = "geminireset-2129336314948681895".into();
        news2.feed_items[0].source = "geminireset.app".into();
        let dash2 = advisor::build_dashboard(&store, news2.clone(), "ko");
        let a2 = notifier
            .evaluate_at(&dash2, &settings, base + Duration::minutes(10))
            .await;
        assert!(a2.is_empty(), "Same canonical tweet ID must not double-fire: {:?}", a2);

        // Third poll: a brand-new Codex reset arrives 10h late (tracker lag < 48h) -> MUST fire once!
        let mut news3 = news2;
        news3.feed_items.insert(
            0,
            NewsFeedItem {
                id: "claudereset-codex-2129500000000000001".into(),
                source: "claude-resets.com".into(),
                provider: Some(ProviderKind::Codex),
                author: "Tibo (@thsottiaux)".into(),
                title: "Reset is done for everyone".into(),
                text: "Reset is done for everyone".into(),
                url: Some("https://x.com/thsottiaux/status/2129500000000000001".into()),
                published_at: Some((base - Duration::hours(10)).to_rfc3339()),
                kind: "official".into(),
                is_reset_signal: true,
            },
        );
        let dash3 = advisor::build_dashboard(&store, news3, "ko");
        let a3 = notifier
            .evaluate_at(&dash3, &settings, base + Duration::minutes(20))
            .await;
        assert_eq!(a3.len(), 1, "Delayed tracker catch-up must fire once: {:?}", a3);
        assert!(a3[0].0.contains("Codex") && a3[0].0.contains("공식 글로벌 리셋 발동"));
        assert!(notifier.mobile.recent_alerts(32).is_empty());
        notifier.send_test().await.unwrap();
        let alerts = notifier.mobile.recent_alerts(32);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].category, MobileAlertCategory::QuotaReset);
        assert_eq!(alerts[0].target, MobileAlertTarget::Quotas);
    }

    #[tokio::test]
    async fn detects_early_weekly_quota_jump_and_ignores_normal_or_banked_resets() {
        use crate::advisor;
        use crate::models::{BankedResetCredit, NewsSnapshot, PersistedStore};

        let notifier = Notifier::new();
        let settings = NotificationSettings::default();
        let base = Utc::now();

        // Account 1: Antigravity Gemini Weekly at 42%, scheduled reset 72h away -> early global reset!
        let mut agy = make_acc(42.0, 604_800, "Gemini Weekly (7d)", 72 * 3600);
        agy.id = "agy-1".into();
        agy.provider = ProviderKind::Antigravity;
        agy.label = "agy@example.com".into();
        agy.windows[0].resets_at = Some(base + Duration::hours(72));

        // Account 2: Codex Weekly at 30%, scheduled reset 48h away, WITH 1 banked reset -> user redeems it!
        let mut codex_banked = make_acc(30.0, 604_800, "Weekly (7d)", 48 * 3600);
        codex_banked.id = "codex-banked".into();
        codex_banked.provider = ProviderKind::Codex;
        codex_banked.label = "banked@example.com".into();
        codex_banked.windows[0].resets_at = Some(base + Duration::hours(48));
        codex_banked.api_banked_resets.push(BankedResetCredit {
            id: "br-1".into(),
            label: "Free reset".into(),
            expires_at: Some(base + Duration::days(7)),
            source: "codex_api".into(),
            grant_id: None,
            usable_now: Some(true),
            use_requires_limit: Some(false),
            effective_expires_at: None,
            cutoff_by_subscription: None,
            survival_policy: None,
            clears: vec![],
        });

        // Account 3: Claude Weekly at 20%, scheduled reset in 10m -> normal scheduled reset!
        let mut claude_sched = make_acc(20.0, 604_800, "Weekly (7d)", 600);
        claude_sched.id = "claude-sched".into();
        claude_sched.provider = ProviderKind::Claude;
        claude_sched.label = "sched@example.com".into();
        claude_sched.windows[0].resets_at = Some(base + Duration::minutes(10));

        let mut store = PersistedStore {
            accounts: vec![agy, codex_banked, claude_sched],
            ..Default::default()
        };

        // Baseline snapshot
        let dash1 = advisor::build_dashboard(&store, NewsSnapshot::default(), "ko");
        let a1 = notifier.evaluate_at(&dash1, &settings, base).await;
        assert!(a1.is_empty(), "Baseline must not fire early-reset alert: {:?}", a1);

        // 15 minutes later:
        // - Antigravity jumps 42% -> 100% with 71h45m still left before prev resets_at -> ALERT!
        // - Codex jumps 30% -> 100% because user redeemed their banked reset (1 -> 0) -> NO early-global alert!
        // - Claude jumps 20% -> 100% because its scheduled reset passed 5m ago -> NO early-global alert!
        let t2 = base + Duration::minutes(15);
        store.accounts[0].windows[0].remaining_percent = Some(100.0);
        store.accounts[0].windows[0].resets_at = Some(t2 + Duration::days(7));

        store.accounts[1].windows[0].remaining_percent = Some(100.0);
        store.accounts[1].api_banked_resets.clear();

        store.accounts[2].windows[0].remaining_percent = Some(100.0);
        store.accounts[2].windows[0].resets_at = Some(t2 + Duration::days(7));

        let dash2 = advisor::build_dashboard(&store, NewsSnapshot::default(), "ko");
        let a2 = notifier.evaluate_at(&dash2, &settings, t2).await;
        let early_alerts: Vec<_> = a2
            .iter()
            .filter(|(t, _)| t.contains("조기 주간 리셋 감지"))
            .collect();
        assert_eq!(
            early_alerts.len(),
            1,
            "Only Antigravity early jump should fire: {:?}",
            early_alerts
        );
        assert!(early_alerts[0].0.contains("Antigravity"));
        assert!(early_alerts[0].1.contains("42% → 100%"));
    }
}
