use crate::{
    AppState, activate_codex_internal, harness, is_allowed_origin, models,
    remote::{self, AuthenticatedDevice, BridgeFuture, RemoteBridge, RemoteConfig},
};
use axum::{
    Json,
    extract::{
        Path, Query, State,
        ws::{WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use chat_protocol::{
    ApprovalResolution, AttachmentRef, ChatItem, ChatItemKind, ChatRole, ContinueFrom, CookOrderProjection,
    GitStatusInfo, GitWorktreeInfo, HarnessThreadSummary, Provider, ProviderCapabilities, ProviderSettings, RecentWorkspace,
    RemoteRecentSession, RemoteSessionTranscript, RemoteStatus, SideQuestionRequest, ThreadCommandRequest,
    ThreadSnapshot, AlertCursor, MobileAlert, RemoteActionReply, RemoteQuotas, RemoteQuotasQuery,
    RemoteStart5hReq, RemoteActivateAccountReq, RemoteToggleNotificationsReq, RemoteRefreshQuotasReq,
};
use serde::Deserialize;
use std::{
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::broadcast;
use uuid::Uuid;

pub(crate) fn map_provider(kind: models::ProviderKind) -> Provider {
    match kind {
        models::ProviderKind::Codex => Provider::Codex,
        models::ProviderKind::Claude => Provider::Claude,
        models::ProviderKind::Antigravity => Provider::Antigravity,
    }
}

fn provider_kind(provider: Provider) -> models::ProviderKind {
    match provider {
        Provider::Codex => models::ProviderKind::Codex,
        Provider::Claude => models::ProviderKind::Claude,
        Provider::Antigravity => models::ProviderKind::Antigravity,
    }
}

/// At most `max_chars` characters of `text`, marked when something was cut.
fn clip(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// Projects strictly non-secret Cook Order quota summaries for desktop WS & paired mobile clients.
pub async fn project_cook_order(state: &AppState) -> Vec<CookOrderProjection> {
    let snapshot = state.store.snapshot().await;
    let news = state.news.read().await.clone();
    // The dashboard also looks up local provider identities. Keep that synchronous
    // work off the runtime worker handling the handshake and heartbeat.
    let Ok(dash) = tokio::task::spawn_blocking(move || {
        crate::advisor::build_dashboard(&snapshot, news, "en")
    }).await else {
        return Vec::new();
    };
    let active_by_id: std::collections::HashMap<&str, bool> = dash
        .accounts
        .iter()
        .map(|a| (a.id.as_str(), a.is_active_local))
        .collect();

    dash.recommendations
        .into_iter()
        .map(|rec| CookOrderProjection {
            rank: rec.rank,
            is_active_local: active_by_id
                .get(rec.account_id.as_str())
                .copied()
                .unwrap_or(false),
            account_id: rec.account_id,
            provider: map_provider(rec.provider),
            label: harness::mobile_alerts::public_text(&rec.label),
            tier_label: rec.tier_label,
            urgency: rec.urgency,
            session_remaining: rec.session_remaining,
            session_5h_mode: rec.session_5h_mode.map(|m| m.as_str().to_owned()),
            weekly_remaining: rec.weekly_remaining,
            headline: harness::mobile_alerts::public_text(&rec.headline),
        })
        .collect()
}

/// Recent native sessions offered to a paired device.
const RECENT_SESSIONS: usize = 90;
/// The archive scans at most 600 Codex, 400 Claude and 200 Antigravity candidates.
const RECENT_CANDIDATES: usize = 1_200;
/// How long one listing of the session files answers every device's polls.
const RECENT_SESSIONS_TTL: Duration = Duration::from_secs(3);
/// Workspace folders offered in the device's new-chat picker.
const RECENT_WORKSPACES: usize = 24;
/// Characters of the last message shown under a session's title.
const PREVIEW_CHARS: usize = 160;
/// The newest messages of a transcript a device may read, and the size of each.
const TRANSCRIPT_MESSAGES: usize = 200;
const TRANSCRIPT_MESSAGE_CHARS: usize = 16_000;

/// One listing of the native session files, shared by every poll within the TTL.
/// The lock is held while listing, so concurrent polls wait for one disk scan
/// instead of each starting their own.
#[derive(Default)]
struct RecentCache(tokio::sync::Mutex<Option<(Instant, Arc<Vec<RemoteRecentSession>>)>>);

impl RecentCache {
    async fn get(
        &self,
        list: impl FnOnce() -> Vec<crate::sessions::SessionSummary> + Send + 'static,
    ) -> Arc<Vec<RemoteRecentSession>> {
        let mut cached = self.0.lock().await;
        if let Some((at, sessions)) = cached.as_ref()
            && at.elapsed() < RECENT_SESSIONS_TTL
        {
            return sessions.clone();
        }
        let listed = tokio::task::spawn_blocking(list).await.unwrap_or_default();
        // What a device may see can change at any moment, so that is decided per read.
        let sessions = Arc::new(listed.into_iter().filter_map(project_recent_session).collect::<Vec<_>>());
        *cached = Some((Instant::now(), sessions.clone()));
        sessions
    }
}

struct AppRemoteBridge {
    state: std::sync::Weak<AppState>,
    /// The read-only remote view. Mutations go through `acting_for`.
    harness: harness::HarnessManager,
    auth: remote::RemoteAuthStore,
    recent: RecentCache,
}

/// The bridge a remote listener serves paired devices through.
pub fn remote_bridge(state: &Arc<AppState>) -> Arc<dyn RemoteBridge> {
    Arc::new(AppRemoteBridge {
        harness: state.harness.remote_only(),
        auth: state.remote.auth.clone(),
        state: Arc::downgrade(state),
        recent: RecentCache::default(),
    })
}

impl AppRemoteBridge {
    async fn fresh_quotas(
        &self,
        lang: Option<String>,
        range: Option<String>,
    ) -> Result<RemoteActionReply, String> {
        let quotas = self.quotas(RemoteQuotasQuery { lang, range }).await?;
        Ok(RemoteActionReply {
            ok: true,
            message: None,
            quotas: Some(quotas),
        })
    }

    /// A handle limited to what this device's scopes allow.
    fn acting_for(&self, device: &AuthenticatedDevice) -> harness::HarnessManager {
        self.harness
            .with_remote_scope(device.allow_write, device.allow_approvals)
    }

    /// The cached listing, minus any session open in a thread the desktop unshared.
    async fn visible_recent_sessions(&self) -> Vec<RemoteRecentSession> {
        let sessions = self
            .recent
            .get(|| crate::sessions::list_unified_sessions_with_options(RECENT_CANDIDATES, false))
            .await;
        balanced_recent_sessions(&sessions, |provider, id| self.harness.may_resume(provider, id))
    }
}

/// Project native sessions for a paired device: title, workspace, model, a short
/// preview of the last message and the ID to resume with. Account details and
/// background workers stay behind. The live sharing filter runs on every cache read.
fn project_recent_session(session: crate::sessions::SessionSummary) -> Option<RemoteRecentSession> {
    let provider = map_provider(session.provider);
    let resume_id = session.resume_id?;
    if session.is_background_worker || !harness::valid_resume_id(&resume_id) {
        return None;
    }
    let preview = session
        .last_assistant_message
        .or(session.last_user_message)
        .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|text| !text.is_empty())
        .map(|text| clip(&text, PREVIEW_CHARS));
    Some(RemoteRecentSession {
        id: session.id,
        provider,
        title: session.title,
        cwd: session.cwd,
        project: session.project,
        model: session.model,
        updated_at: Some(session.updated_at.to_rfc3339()),
        resume_id,
        cli_resumable: session.cli_resumable,
        message_count: u32::try_from(session.message_count).unwrap_or(u32::MAX),
        preview,
        status: session.status,
        live_activity: session.live_activity.map(|s| clip(&s, 96)),
    })
}

fn balanced_recent_sessions(
    sessions: &[RemoteRecentSession],
    may_resume: impl Fn(Provider, &str) -> bool,
) -> Vec<RemoteRecentSession> {
    let visible: Vec<_> = sessions.iter()
        .filter(|s| may_resume(s.provider, &s.resume_id)).collect();
    let mut counts = std::collections::HashMap::new();
    for session in &visible {
        *counts.entry(session.provider).or_insert(0usize) += 1;
    }
    // Reserve each provider's share first, then fill unused slots in listing order.
    for count in counts.values_mut() {
        *count = (*count).min(RECENT_SESSIONS / 3);
    }
    let mut spare = RECENT_SESSIONS - counts.values().sum::<usize>();
    visible.into_iter().filter(|session| {
        let reserved = counts.get_mut(&session.provider).expect("counted visible provider");
        let slots = if *reserved > 0 { reserved } else { &mut spare };
        if *slots == 0 { return false; }
        *slots -= 1;
        true
    }).cloned().collect()
}

/// Normalize workspace paths to Unicode NFC in-process so macOS NFD/NFC spellings
/// collapse to the same deduplication key while preserving each original spelling for launch.
fn workspace_keys(paths: &[&str]) -> Vec<String> {
    let nfc = icu_normalizer::ComposingNormalizer::new_nfc();
    paths.iter().map(|path| nfc.normalize(path).into_owned()).collect()
}

/// The distinct workspace folders of the sessions a device may see, in their order
/// (most recent first). Each carries the provider last used there.
fn project_recent_cwds(sessions: &[RemoteRecentSession]) -> Vec<RecentWorkspace> {
    let mut seen = std::collections::HashSet::new();
    let mut folders = Vec::new();
    for session in sessions {
        if let Some(path) = session.cwd.as_deref().map(|s| s.trim_end_matches('/')).filter(|s| !s.is_empty() && !s.contains('\0')) {
            folders.push((session, path));
        }
    }
    let paths: Vec<_> = folders.iter().map(|(_, path)| *path).collect();
    folders.into_iter().zip(workspace_keys(&paths))
        .filter_map(|((session, path), key)| {
            if !seen.insert(key) {
                return None;
            }
            let project = session
                .project
                .clone()
                .filter(|project| !project.trim().is_empty())
                .or_else(|| path.rsplit('/').next().map(str::to_owned))
                .unwrap_or_default();
            Some(RecentWorkspace {
                path: path.to_owned(),
                project,
                provider: session.provider,
            })
        })
        .take(RECENT_WORKSPACES)
        .collect()
}

/// Project one native session into a read-only transcript for a paired device. A
/// background worker, or a session `may_resume` refuses, answers like an unknown ID.
fn project_transcript(
    detail: crate::sessions::SessionDetail,
    may_resume: impl Fn(Provider, &str) -> bool,
) -> Result<RemoteSessionTranscript, String> {
    let summary = detail.summary;
    let provider = map_provider(summary.provider);
    let hidden = summary.is_background_worker
        || summary
            .resume_id
            .as_deref()
            .is_some_and(|id| !may_resume(provider, id));
    if hidden {
        return Err("not_found".into());
    }
    let fallback_time = summary.updated_at.to_rfc3339();
    let skipped = detail.messages.len().saturating_sub(TRANSCRIPT_MESSAGES);
    let items = detail
        .messages
        .into_iter()
        .enumerate()
        .skip(skipped)
        .filter(|(_, message)| !message.text.trim().is_empty())
        .map(|(index, message)| ChatItem {
            id: format!("{}-{index}", summary.id),
            turn_id: None,
            role: if message.role == "user" {
                ChatRole::User
            } else {
                ChatRole::Assistant
            },
            kind: ChatItemKind::Message,
            text: clip(&message.text, TRANSCRIPT_MESSAGE_CHARS),
            title: None,
            status: None,
            tool_name: None,
            command: None,
            cwd: None,
            diff: None,
            parent_tool_use_id: None,
            plan_steps: Vec::new(),
            metadata: serde_json::Value::Null,
            timestamp: message.timestamp.unwrap_or_else(|| fallback_time.clone()),
        })
        .collect();
    Ok(RemoteSessionTranscript {
        id: summary.id,
        provider,
        title: summary.title,
        cwd: summary.cwd,
        project: summary.project,
        cli_resumable: summary.cli_resumable,
        status: summary.status,
        live_activity: summary.live_activity.map(|s| clip(&s, 96)),
        updated_at: Some(fallback_time),
        items,
    })
}

mod quota_projection {
    use super::{map_provider, models};
    use crate::{analytics, harness::mobile_alerts::public_text};
    use chat_protocol::*;
    use sha2::{Digest, Sha256};

    // Provider reset IDs can embed the redeemable grant ID. These IDs are display keys.
    fn display_id(id: &str) -> String {
        format!("{:x}", Sha256::digest(id.as_bytes()))
    }

    // Keep the advisor's scoring inputs in sync with the desktop. Its action tip
    // quotes scheduled announcements, so substitute a quota-only description.
    pub(super) fn dashboard_news(
        mut news: models::NewsSnapshot,
        lang: &str,
    ) -> models::NewsSnapshot {
        for reset in &mut news.upcoming_resets {
            reset.author = reset.provider.display_name().to_owned();
            reset.summary = if lang == "ko" {
                "예정된 쿼터 리셋"
            } else {
                "Scheduled quota reset"
            }
            .into();
        }
        news
    }

    pub(super) fn project(
        snapshot: &models::PersistedStore,
        dash: models::DashboardResponse,
        usage: analytics::UsageAnalytics,
        monthly: Option<&analytics::UsageAnalytics>,
    ) -> RemoteQuotas {
        let baseline = monthly.unwrap_or(&usage);
        let monthly_utilization_pct = baseline.overall_utilization_pct;
        let monthly_utilized_usd = Some(baseline.total_utilized_usd);
        let accounts_by_id: std::collections::HashMap<_, _> = snapshot
            .accounts
            .iter()
            .map(|a| (a.id.as_str(), a))
            .collect();
        let accounts = dash
            .accounts
            .into_iter()
            .map(|acc| {
                let startable = accounts_by_id
                    .get(acc.id.as_str())
                    .map(|record| crate::startable_5h_windows(record, dash.generated_at))
                    .unwrap_or_default();
                account_card(acc, startable.into_iter().map(|(id, _)| id).collect())
            })
            .collect();
        RemoteQuotas {
            generated_at: dash.generated_at.to_rfc3339(),
            range: usage.range.clone(),
            notifications_enabled: dash.notifications.enabled,
            auto_start_5h_enabled: dash.auto_start_5h.enabled,
            monthly_utilization_pct,
            monthly_utilized_usd,
            summary: dash.summary.into(),
            recommendations: dash.recommendations.into_iter().map(Into::into).collect(),
            accounts,
            timeline: dash
                .timeline
                .into_iter()
                .filter(|e| {
                    matches!(
                        e.kind.as_str(),
                        "weekly_reset"
                            | "banked_expiry"
                            | "subscription_end"
                            | "renewal"
                            | "credit_expiry"
                            | "perk_credit_expiry"
                            | "global_reset"
                            | "promo_expiry"
                    )
                })
                .map(Into::into)
                .collect(),
            analytics: Some(usage.into()),
        }
    }

    impl From<models::DashboardSummary> for RemoteDashboardSummary {
        fn from(row: models::DashboardSummary) -> Self {
            Self {
                total_accounts: row.total_accounts,
                total_banked_resets: row.total_banked_resets,
                expiring_banked_resets_72h: row.expiring_banked_resets_72h,
                expiring_banked_resets_7d: row.expiring_banked_resets_7d,
                upcoming_renewals_7d: row.upcoming_renewals_7d,
                ending_subscriptions_7d: row.ending_subscriptions_7d,
                ending_subscriptions_14d: row.ending_subscriptions_14d,
                total_remaining_tokens: row.total_remaining_tokens,
                total_banked_tokens: row.total_banked_tokens,
                total_available_tokens: row.total_available_tokens,
                total_remaining_weekly_value_usd: row.total_remaining_weekly_value_usd,
                total_available_value_usd: row.total_available_value_usd,
                monthly_cost_krw: row.monthly_cost_krw,
                monthly_cost_usd: row.monthly_cost_usd,
            }
        }
    }

    impl From<models::BurnRecommendation> for RemoteBurnRecommendation {
        fn from(row: models::BurnRecommendation) -> Self {
            Self {
                rank: row.rank,
                account_id: row.account_id,
                provider: map_provider(row.provider),
                provider_name: row.provider_name,
                label: public_text(&row.label),
                tier_label: row.tier_label,
                score: row.score,
                urgency: row.urgency,
                headline: public_text(&row.headline),
                action_tip: public_text(&row.action_tip),
                reasons: row.reasons.iter().map(|reason| public_text(reason)).collect(),
                session_remaining: row.session_remaining,
                session_5h_mode: row.session_5h_mode.map(|m| m.as_str().to_owned()),
                weekly_remaining: row.weekly_remaining,
                remaining_weekly_tokens: row.remaining_weekly_tokens,
                total_available_tokens: row.total_available_tokens,
                remaining_weekly_value_usd: row.remaining_weekly_value_usd,
                total_available_value_usd: row.total_available_value_usd,
                banked_count: row.banked_count,
                earliest_banked_expiry_hours: row.earliest_banked_expiry_hours,
                renewal_days_left: row.renewal_days_left,
                auto_renew: row.auto_renew,
                subscription_cutoff_risk: row.subscription_cutoff_risk,
                surviving_banked_count: row.surviving_banked_count,
            }
        }
    }

    fn account_card(
        row: models::PublicAccount,
        startable_window_ids: Vec<String>,
    ) -> RemoteAccountCard {
        RemoteAccountCard {
            id: row.id,
            provider: map_provider(row.provider),
            provider_name: row.provider_name,
            label: public_text(&row.label),
            plan: row.plan,
            tier_label: row.token_estimate.tier_label.clone(),
            has_credentials: row.has_credentials,
            is_active_local: row.is_active_local,
            enabled: row.enabled,
            burn_score: row.burn_score,
            burn_reasons: row.burn_reasons.iter().map(|reason| public_text(reason)).collect(),
            auto_renew: row.billing.auto_renew,
            monthly_cost: row.billing.monthly_cost,
            currency: row.billing.currency,
            next_renewal_iso: row.next_renewal_iso,
            renewal_days_left: row.renewal_days_left,
            extra_credits_balance: row.extra_credits_balance,
            extra_credits_is_prepaid: row.billing.extra_credits_is_prepaid,
            manual_promo_credits_usd: row.billing.manual_promo_credits_usd,
            manual_promo_credits_expires_at: row.billing.manual_promo_credits_expires_at,
            windows: row.windows.into_iter().map(Into::into).collect(),
            session_5h_mode: row.session_5h_mode.map(|m| m.as_str().to_owned()),
            startable_window_ids,
            banked_resets: row.banked_resets.into_iter().map(Into::into).collect(),
            token_estimate: row.token_estimate.into(),
            last_synced_at: row.last_synced_at.map(|at| at.to_rfc3339()),
            sync_failed: row.last_error.is_some(),
            perks: row
                .perks
                .items
                .into_iter()
                .filter(|perk| perk.availability != "unavailable_in_region")
                .map(Into::into)
                .collect(),
        }
    }

    impl From<models::SubscriptionPerk> for RemotePerk {
        fn from(row: models::SubscriptionPerk) -> Self {
            Self {
                id: row.id,
                title: public_text(&row.title),
                summary: public_text(&row.summary),
                availability: row.availability,
                resets_monthly: row.resets_monthly,
                requires_claim: row.requires_claim,
                claimed: row.claimed,
                estimated_monthly_usd: row.estimated_monthly_usd,
            }
        }
    }

    impl From<models::QuotaWindow> for RemoteQuotaWindow {
        fn from(row: models::QuotaWindow) -> Self {
            Self {
                id: row.id,
                label: public_text(&row.label),
                remaining_percent: row.remaining_percent,
                used_percent: row.used_percent,
                window_seconds: row.window_seconds,
                resets_at: row.resets_at.map(|at| at.to_rfc3339()),
            }
        }
    }

    impl From<models::BankedResetCredit> for RemoteBankedReset {
        fn from(row: models::BankedResetCredit) -> Self {
            Self {
                id: display_id(&row.id),
                label: public_text(&row.label),
                expires_at: row.expires_at.map(|at| at.to_rfc3339()),
                effective_expires_at: row.effective_expires_at.map(|at| at.to_rfc3339()),
                cutoff_by_subscription: row.cutoff_by_subscription.unwrap_or(false),
                survival_policy: row.survival_policy,
                usable_now: row.usable_now,
                use_requires_limit: row.use_requires_limit,
            }
        }
    }

    impl From<models::TokenEstimate> for RemoteTokenEstimate {
        fn from(row: models::TokenEstimate) -> Self {
            Self {
                tier_label: public_text(&row.tier_label),
                effective_monthly_usd: row.effective_monthly_usd,
                weekly_capacity_tokens: row.weekly_capacity_tokens,
                remaining_weekly_tokens: row.remaining_weekly_tokens,
                banked_reset_tokens: row.banked_reset_tokens,
                total_available_tokens: row.total_available_tokens,
                remaining_weekly_value_usd: row.remaining_weekly_value_usd,
                banked_reset_value_usd: row.banked_reset_value_usd,
                total_available_value_usd: row.total_available_value_usd,
                daily_burn_target_usd: row.daily_burn_target_usd,
                actual_7d_tokens: row.actual_7d_tokens,
                burn_pace: row.burn_pace.map(Into::into),
                burn_plan: row.burn_plan.map(Into::into),
            }
        }
    }

    impl From<models::BurnPace> for RemoteBurnPace {
        fn from(row: models::BurnPace) -> Self {
            Self {
                avg_daily_tokens: row.avg_daily_tokens,
                required_daily_tokens: row.required_daily_tokens,
                projected_waste_tokens: row.projected_waste_tokens,
                projected_days_to_empty: row.projected_days_to_empty,
                status: row.status,
                daily_history: row.daily_history.into_iter().map(Into::into).collect(),
            }
        }
    }

    impl From<models::DailyTokenBucket> for RemoteDailyTokenBucket {
        fn from(row: models::DailyTokenBucket) -> Self {
            Self {
                date: row.date,
                tokens: row.tokens,
            }
        }
    }

    impl From<models::BurnPlan> for RemoteBurnPlan {
        fn from(row: models::BurnPlan) -> Self {
            Self {
                deadline_at: row.deadline_at.map(|at| at.to_rfc3339()),
                must_burn_usd: row.must_burn_usd,
                must_burn_tokens: row.must_burn_tokens,
                firm_usd: row.firm_usd,
                conditional_usd: row.conditional_usd,
                banked_included: row.banked_included,
                pressure_usd_per_day: row.pressure_usd_per_day,
            }
        }
    }

    impl From<models::TimelineEvent> for RemoteTimelineEvent {
        fn from(row: models::TimelineEvent) -> Self {
            Self {
                id: display_id(&row.id),
                kind: row.kind,
                at: row.at.to_rfc3339(),
                nominal_at: row.nominal_at.map(|at| at.to_rfc3339()),
                days_from_now: row.days_from_now,
                provider: row.provider.map(map_provider),
                account_id: row.account_id,
                account_label: public_text(&row.account_label),
                title: public_text(&row.title),
                detail: public_text(&row.detail),
                urgent: row.urgent,
                value_usd: row.value_usd,
                tokens: row.tokens,
                remaining_percent: row.remaining_percent,
                policy_tag: row.policy_tag,
                policy_note: row.policy_note,
            }
        }
    }

    impl From<analytics::UsageAnalytics> for RemoteUsageAnalytics {
        fn from(row: analytics::UsageAnalytics) -> Self {
            Self {
                range: row.range,
                billed_months: row.billed_months,
                monthly_subscription_usd: row.monthly_subscription_usd,
                period_subscription_usd: row.period_subscription_usd,
                overall_utilization_pct: row.overall_utilization_pct,
                total_utilized_usd: Some(row.total_utilized_usd),
                total_idle_usd: Some(row.total_idle_usd),
                api_equivalent_usd_30d: row.api_equivalent_usd_30d,
                roi_multiplier: row.roi_multiplier,
                total_tokens_30d: row.total_tokens_30d,
                total_sessions_30d: row.total_sessions_30d,
                archive_since: row.archive_since,
                archive_days: Some(u32::try_from(row.archive_days).unwrap_or(u32::MAX)),
                chart_buckets: if row.chart_buckets.is_empty() {
                    row.daily_14d
                        .into_iter()
                        .map(|day| RemoteChartBucket {
                            label: day.date.get(5..).unwrap_or(&day.date).to_owned(),
                            key: day.date,
                            tokens: day.tokens,
                            api_usd: day.api_usd,
                            granularity: "day".into(),
                        })
                        .collect()
                } else {
                    row.chart_buckets.into_iter().map(Into::into).collect()
                },
                by_account: row.by_account.into_iter().map(Into::into).collect(),
                by_provider: row.by_provider.into_iter().map(Into::into).collect(),
                top_models: row.top_models.into_iter().map(Into::into).collect(),
                top_projects: row.top_projects.into_iter().map(Into::into).collect(),
            }
        }
    }

    impl From<analytics::AccountEfficiencyRow> for RemoteAccountEfficiency {
        fn from(row: analytics::AccountEfficiencyRow) -> Self {
            Self {
                account_id: row.account_id,
                label: public_text(&row.label),
                provider: map_provider(row.provider),
                provider_name: row.provider_name,
                tier_label: row.tier_label,
                monthly_subscription_usd: row.monthly_subscription_usd,
                period_subscription_usd: row.period_subscription_usd,
                utilization_pct: row.utilization_pct,
                utilized_usd: row.utilized_usd,
                idle_usd: row.idle_usd,
                status: row.status,
                tracked_days: row.tracked_days,
                active_days: row.active_days,
                full_burn_weeks: row.full_burn_weeks,
                is_estimated: row.is_estimated,
            }
        }
    }

    impl From<analytics::ProviderSpendRow> for RemoteProviderSpend {
        fn from(row: analytics::ProviderSpendRow) -> Self {
            Self {
                provider: map_provider(row.provider),
                provider_name: public_text(&row.provider_name),
                tokens: row.tokens,
                local_tokens: row.local_tokens,
                api_usd: row.api_usd,
                monthly_subscription_usd: row.monthly_subscription_usd,
                period_subscription_usd: row.period_subscription_usd,
                utilization_pct: row.utilization_pct,
                utilized_usd: row.utilized_usd,
                idle_usd: row.idle_usd,
                active_days: row.active_days,
                status: row.status,
                roi_multiplier: row.roi_multiplier,
                sessions: row.sessions,
                fast_tokens: row.fast_tokens,
            }
        }
    }

    impl From<analytics::ModelSpendRow> for RemoteModelSpend {
        fn from(row: analytics::ModelSpendRow) -> Self {
            Self {
                model: public_text(&row.model),
                provider: map_provider(row.provider),
                speed_tier: row.speed_tier.as_deref().map(public_text),
                tokens: row.tokens,
                api_usd: row.api_usd,
            }
        }
    }

    impl From<analytics::ProjectSpendRow> for RemoteProjectSpend {
        fn from(row: analytics::ProjectSpendRow) -> Self {
            Self {
                project: row.project,
                provider: map_provider(row.provider),
                tokens: row.tokens,
                api_usd: row.api_usd,
                sessions: row.sessions,
            }
        }
    }

    impl From<analytics::ChartSpendBucket> for RemoteChartBucket {
        fn from(row: analytics::ChartSpendBucket) -> Self {
            Self {
                key: row.key,
                label: public_text(&row.label),
                tokens: row.tokens,
                api_usd: row.api_usd,
                granularity: row.granularity,
            }
        }
    }
}

fn remote_start_5h_error(error: crate::Start5hError) -> Result<RemoteActionReply, String> {
    match error {
        crate::Start5hError::AccountNotFound => Err("account_not_found".into()),
        // Provider diagnostics can include private details. Only expose our own messages.
        crate::Start5hError::Provider(_) => Err("start_failed".into()),
        _ => Ok(RemoteActionReply {
            ok: false,
            message: Some(error.message().into()),
            quotas: None,
        }),
    }
}

impl RemoteBridge for AppRemoteBridge {
    fn capabilities(&self) -> BridgeFuture<'_, Vec<ProviderCapabilities>> {
        Box::pin(async move { self.harness.probe_capabilities().await })
    }

    fn cook_order(&self) -> BridgeFuture<'_, Vec<CookOrderProjection>> {
        Box::pin(async move {
            match self.state.upgrade() {
                Some(state) => project_cook_order(&state).await,
                None => Vec::new(),
            }
        })
    }

    fn alert_head(&self) -> BridgeFuture<'_, AlertCursor> {
        Box::pin(async { self.harness.mobile_alerts().head_cursor() })
    }

    fn recent_alerts(&self) -> BridgeFuture<'_, Vec<MobileAlert>> {
        Box::pin(async {
            let mut alerts = self
                .harness
                .mobile_alerts()
                .recent_alerts(harness::mobile_alerts::HISTORY_LIMIT);
            alerts.retain(|alert| self.harness.alert_visible(alert));
            alerts.drain(..alerts.len().saturating_sub(32));
            alerts
        })
    }

    fn quotas(&self, query: RemoteQuotasQuery) -> BridgeFuture<'_, Result<RemoteQuotas, String>> {
        Box::pin(async move {
            use crate::analytics::AnalyticsRange;
            let state = self.state.upgrade().ok_or("unavailable")?;
            let snapshot = state.store.snapshot().await;
            let news = state.news.read().await.clone();
            let lang = if query.lang.as_deref() == Some("ko") {
                "ko"
            } else {
                "en"
            };
            let range = match query.range.as_deref() {
                Some("90d") => AnalyticsRange::Days90,
                Some("365d") => AnalyticsRange::Days365,
                Some("all") => AnalyticsRange::All,
                _ => AnalyticsRange::Days30,
            };
            tokio::task::spawn_blocking(move || {
                let news = quota_projection::dashboard_news(news, lang);
                let dashboard = crate::advisor::build_dashboard(&snapshot, news, lang);
                let usage = crate::analytics_for_dashboard(&snapshot, &dashboard, range);
                let monthly = (range != AnalyticsRange::Days30).then(|| {
                    crate::analytics_for_dashboard(&snapshot, &dashboard, AnalyticsRange::Days30)
                });
                quota_projection::project(&snapshot, dashboard, usage, monthly.as_ref())
            })
            .await
            .map_err(|_| "unavailable".into())
        })
    }

    fn refresh_quotas(
        &self,
        req: RemoteRefreshQuotasReq,
    ) -> BridgeFuture<'_, Result<RemoteActionReply, String>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or("unavailable")?;
            if let Some(id) = req.account_id {
                crate::sync_account_serialized(&state, &id)
                    .await
                    .ok_or("account_not_found")?;
            } else {
                crate::refresh_all_accounts(&state).await;
            }
            crate::evaluate_notifications_now(&state).await;
            self.fresh_quotas(req.lang, req.range).await
        })
    }

    fn start_5h(
        &self,
        req: RemoteStart5hReq,
    ) -> BridgeFuture<'_, Result<RemoteActionReply, String>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or("unavailable")?;
            let start = tokio::spawn(async move {
                crate::start_manual_window(&state, &req.account_id, req.window_id.as_deref()).await?;
                crate::evaluate_notifications_now(&state).await;
                Ok(())
            })
            .await
            .map_err(|_| "unavailable")?;
            if let Err(error) = start {
                return remote_start_5h_error(error);
            }
            self.fresh_quotas(req.lang, req.range).await
        })
    }

    fn activate_account(
        &self,
        req: RemoteActivateAccountReq,
    ) -> BridgeFuture<'_, Result<RemoteActionReply, String>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or("unavailable")?;
            tokio::spawn(async move {
                match req.provider {
                    Provider::Codex => activate_codex_internal(&state, &req.account_id).await,
                    Provider::Claude => {
                        crate::activate_claude_internal(&state, &req.account_id).await
                    }
                    Provider::Antigravity => {
                        crate::activate_antigravity_internal(&state, &req.account_id).await
                    }
                }
            })
            .await
            .map_err(|_| "unavailable")?
            .map_err(|_| "activation_failed")?;
            Ok(RemoteActionReply {
                ok: true,
                message: None,
                quotas: None,
            })
        })
    }

    fn toggle_notifications(
        &self,
        req: RemoteToggleNotificationsReq,
    ) -> BridgeFuture<'_, Result<RemoteActionReply, String>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or("unavailable")?;
            let _guard = state.notification_settings_lock.lock().await;
            let mut settings = state.store.snapshot().await.notifications;
            settings.enabled = req.enabled;
            state
                .store
                .update_notifications(settings)
                .await
                .map_err(|_| "unavailable")?;
            Ok(RemoteActionReply {
                ok: true,
                message: None,
                quotas: None,
            })
        })
    }

    fn list_threads(&self) -> BridgeFuture<'_, Vec<HarnessThreadSummary>> {
        Box::pin(async move { self.harness.list_threads() })
    }

    fn get_snapshot(&self, thread_id: String) -> BridgeFuture<'_, Option<ThreadSnapshot>> {
        Box::pin(async move { self.harness.get_snapshot(&thread_id) })
    }

    fn recent_sessions(&self) -> BridgeFuture<'_, Vec<RemoteRecentSession>> {
        Box::pin(self.visible_recent_sessions())
    }

    fn recent_cwds(&self) -> BridgeFuture<'_, Vec<RecentWorkspace>> {
        Box::pin(async move {
            let sessions = self.visible_recent_sessions().await;
            tokio::task::spawn_blocking(move || project_recent_cwds(&sessions)).await.unwrap_or_default()
        })
    }

    fn session_transcript<'a>(
        &'a self,
        provider: Provider,
        id: &'a str,
    ) -> BridgeFuture<'a, Result<RemoteSessionTranscript, String>> {
        Box::pin(async move {
            let (kind, id) = (provider_kind(provider), id.to_owned());
            let detail =
                tokio::task::spawn_blocking(move || crate::sessions::get_session_detail(kind, &id))
                    .await
                    .ok()
                    .flatten()
                    .ok_or("not_found")?;
            project_transcript(detail, |provider, id| self.harness.may_resume(provider, id))
        })
    }

    fn close_thread<'a>(
        &'a self,
        device: AuthenticatedDevice,
        thread_id: &'a str,
    ) -> BridgeFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.acting_for(&device).close_thread(thread_id).await
        })
    }

    fn create_thread(
        &self,
        device: AuthenticatedDevice,
        provider: Provider,
        cwd: Option<String>,
        resume_id: Option<String>,
        settings: Option<ProviderSettings>,
        initial_prompt: Option<String>,
        command_id: String,
    ) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> {
        Box::pin(async move {
            self.acting_for(&device)
                .create_thread(
                    provider,
                    cwd,
                    resume_id,
                    settings,
                    initial_prompt,
                    &command_id,
                )
                .await
        })
    }

    fn create_thread_from_request(
        &self,
        device: AuthenticatedDevice,
        request: remote::router::Create,
    ) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> {
        Box::pin(async move {
            self.acting_for(&device).create_thread_with_worktree(
                request.provider, request.cwd, request.resume_id, request.continue_from,
                request.settings, request.initial_prompt, request.create_worktree, &request.command_id,
            ).await
        })
    }

    fn send_turn(
        &self,
        device: AuthenticatedDevice,
        thread_id: String,
        prompt: String,
        settings: Option<ProviderSettings>,
        command_id: String,
    ) -> BridgeFuture<'_, Result<Option<String>, String>> {
        Box::pin(async move {
            let receipt = self
                .acting_for(&device)
                .send_turn(&thread_id, &prompt, settings, &command_id)
                .await?;
            Ok(Some(receipt.turn_id))
        })
    }

    fn steer_turn(
        &self,
        device: AuthenticatedDevice,
        thread_id: String,
        expected_turn_id: String,
        prompt: String,
        command_id: String,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.acting_for(&device)
                .steer_turn(&thread_id, &expected_turn_id, &prompt, &command_id)
                .await
        })
    }

    fn interrupt_turn(
        &self,
        device: AuthenticatedDevice,
        thread_id: String,
        turn_id: Option<String>,
        command_id: String,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.acting_for(&device)
                .interrupt_turn(&thread_id, turn_id.as_deref(), &command_id)
                .await
        })
    }

    fn resolve_approval(
        &self,
        device: AuthenticatedDevice,
        approval_id: String,
        resolution: ApprovalResolution,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.acting_for(&device)
                .resolve_approval(&approval_id, resolution)
        })
    }

    fn activate_codex_account(
        &self,
        account_id: String,
    ) -> BridgeFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or("gateway stopped")?;
            let (label, _, _) = tokio::spawn(async move {
                activate_codex_internal(&state, &account_id).await
            })
            .await
            .map_err(|e| format!("Codex 전환 작업 중단: {e}"))??;
            Ok(label)
        })
    }

    fn handle_ws(
        &self,
        socket: WebSocket,
        device: AuthenticatedDevice,
        revoke_rx: broadcast::Receiver<String>,
    ) -> BridgeFuture<'_, ()> {
        Box::pin(async move {
            let (auth, id) = (self.auth.clone(), device.device_id.clone());
            // Looked up per command, so a scope edit on the desktop applies at once.
            let scope = move || {
                auth.device(&id).map(|device| harness::RemoteScope {
                    write: device.allow_write,
                    approvals: device.allow_approvals,
                })
            };
            harness::ws::serve_ws(
                socket,
                self.harness.clone(),
                self.cook_order(),
                Some(harness::ws::WsDevice {
                    id: device.device_id,
                    revocations: revoke_rx,
                    scope: Box::new(scope),
                }),
            )
            .await;
        })
    }
}

pub async fn ws_chat(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
        && !is_allowed_origin(origin)
    {
        return (StatusCode::FORBIDDEN, "Forbidden origin").into_response();
    }
    ws.max_message_size(2 * 1024 * 1024)
        .on_upgrade(move |socket| async move {
            harness::ws::serve_ws(socket, state.harness.clone(), project_cook_order(&state), None).await;
        })
        .into_response()
}

pub async fn get_harness_capabilities(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.harness.probe_capabilities_fresh().await)
}

pub async fn get_harness_threads(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.harness.list_threads())
}

pub mod desktop_harness {
    use super::*;
    use axum::response::Response;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use chat_protocol::{AttachmentUploadResponse, SlashCommandInfo};
    use std::{
        fs,
        io::{self, Write},
    };

    const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
    const MAX_ENCODED_BYTES: usize = MAX_IMAGE_BYTES.div_ceil(3) * 4;
    pub const REQUEST_LIMIT: usize = MAX_ENCODED_BYTES + 4096;

    #[derive(Deserialize)]
    pub struct CommandsQuery {
        provider: Provider,
        cwd: Option<String>,
    }

    fn error(status: StatusCode, code: &'static str) -> Response {
        (status, Json(serde_json::json!({ "error": code }))).into_response()
    }

    pub async fn commands(
        State(state): State<Arc<AppState>>,
        Query(query): Query<CommandsQuery>,
    ) -> Result<Json<Vec<SlashCommandInfo>>, Response> {
        let live = state.harness.live_commands(query.provider);
        tokio::task::spawn_blocking(move || {
            harness::commands::discover_commands(query.provider, query.cwd.as_deref(), &live)
        })
        .await
        .map(Json)
        .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "discovery_failed"))
    }

    #[derive(Deserialize)]
    pub struct FilesQuery {
        cwd: String,
        #[serde(default)]
        q: String,
    }

    pub async fn files(Query(query): Query<FilesQuery>) -> Response {
        match tokio::task::spawn_blocking(move || {
            harness::commands::workspace_files(&query.cwd, &query.q)
        })
        .await
        {
            Ok(Ok(files)) => Json(files).into_response(),
            Ok(Err(_)) => error(StatusCode::BAD_REQUEST, "invalid_workspace"),
            Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "discovery_failed"),
        }
    }

    #[derive(Deserialize)]
    pub struct Upload {
        name: String,
        mime: String,
        data_base64: String,
    }

    fn filename(name: &str, ext: &str) -> String {
        let basename = name.rsplit(['/', '\\']).next().unwrap_or("");
        let stem = basename.rsplit_once('.').map_or(basename, |(stem, _)| stem);
        let safe: String = stem
            .chars()
            .take(100)
            .map(|c| {
                if c.is_ascii_alphanumeric() || "._-".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let stem = safe.trim_matches(['.', '_', '-']);
        format!("{}.{ext}", if stem.is_empty() { "image" } else { stem })
    }

    fn save_private(dir: &FsPath, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};

        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let directory = dir.symlink_metadata()?;
        if !directory.is_dir() || directory.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unsafe attachment directory",
            ));
        }
        let path = dir.join(format!("{}-{name}", Uuid::new_v4()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let write = (|| {
            // A shared temp root can contain a private directory owned by another user.
            if file.metadata()?.uid() != directory.uid() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "foreign attachment directory",
                ));
            }
            file.write_all(bytes)
        })();
        if let Err(e) = write {
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        Ok(path)
    }

    type UploadError = (StatusCode, &'static str);

    fn store_upload(dir: &FsPath, upload: Upload) -> Result<AttachmentUploadResponse, UploadError> {
        let ext = match upload.mime.as_str() {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            _ => return Err((StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_image_type")),
        };
        let too_large = (StatusCode::PAYLOAD_TOO_LARGE, "attachment_too_large");
        if upload.data_base64.len() > MAX_ENCODED_BYTES {
            return Err(too_large);
        }
        let bytes = STANDARD
            .decode(upload.data_base64)
            .map_err(|_| (StatusCode::BAD_REQUEST, "invalid_base64"))?;
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(too_large);
        }
        if bytes.is_empty() {
            return Err((StatusCode::BAD_REQUEST, "empty_attachment"));
        }
        let name = filename(&upload.name, ext);
        let path = save_private(dir, &name, &bytes)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "attachment_write_failed"))?;
        Ok(AttachmentUploadResponse {
            path: path.to_string_lossy().into_owned(),
            name,
            size: bytes.len() as u64,
        })
    }

    pub async fn attachments(Json(upload): Json<Upload>) -> Response {
        let dir = std::env::temp_dir().join("nocap-attachments");
        match tokio::task::spawn_blocking(move || store_upload(&dir, upload)).await {
            Ok(Ok(file)) => Json(file).into_response(),
            Ok(Err((status, code))) => error(status, code),
            Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "attachment_write_failed"),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::{MetadataExt, symlink};

        fn upload(mime: &str, data: String) -> Upload {
            Upload {
                name: "../../folder\\my screen.exe".into(),
                mime: mime.into(),
                data_base64: data,
            }
        }

        #[test]
        fn images_have_unique_private_paths_and_mime_extensions() {
            let dir = std::env::temp_dir().join(format!("nocap-upload-test-{}", Uuid::new_v4()));
            for (mime, ext) in [
                ("image/png", "png"),
                ("image/jpeg", "jpg"),
                ("image/webp", "webp"),
                ("image/gif", "gif"),
            ] {
                let write =
                    || store_upload(&dir, upload(mime, STANDARD.encode(b"fixture"))).unwrap();
                let first = write();
                let second = write();
                assert_ne!(first.path, second.path);
                assert_eq!(first.name, format!("my_screen.{ext}"));
                assert_eq!(first.size, 7);
                let path = FsPath::new(&first.path);
                assert_eq!(path.parent(), Some(dir.as_path()));
                assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o600);
                assert_eq!(fs::read(path).unwrap(), b"fixture");
            }
            let alias = dir.with_extension("link");
            symlink(&dir, &alias).unwrap();
            assert!(store_upload(&alias, upload("image/png", STANDARD.encode(b"x"))).is_err());
            fs::remove_file(alias).unwrap();
            fs::remove_dir_all(dir).unwrap();
        }

        #[test]
        fn validates_encoded_and_decoded_size_before_writing() {
            let dir = std::env::temp_dir().join(format!("nocap-upload-test-{}", Uuid::new_v4()));
            for (mime, data, status) in [
                (
                    "image/svg+xml",
                    "AAAA".into(),
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                ),
                ("image/png", "%%%".into(), StatusCode::BAD_REQUEST),
                ("image/png", String::new(), StatusCode::BAD_REQUEST),
                (
                    "image/png",
                    "A".repeat(MAX_ENCODED_BYTES + 1),
                    StatusCode::PAYLOAD_TOO_LARGE,
                ),
                (
                    "image/png",
                    STANDARD.encode(vec![0; MAX_IMAGE_BYTES + 1]),
                    StatusCode::PAYLOAD_TOO_LARGE,
                ),
            ] {
                assert_eq!(
                    store_upload(&dir, upload(mime, data)).unwrap_err().0,
                    status
                );
                assert!(!dir.exists());
            }
            let saved = store_upload(
                &dir,
                upload("image/png", STANDARD.encode(vec![0; MAX_IMAGE_BYTES])),
            )
            .unwrap();
            assert_eq!(saved.size, MAX_IMAGE_BYTES as u64);
            fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[derive(Deserialize)]
pub struct CreateThreadReq {
    pub provider: Provider,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub resume_id: Option<String>,
    /// Start fresh, seeded with the recent turns of a desktop session.
    #[serde(default)]
    pub continue_from: Option<ContinueFrom>,
    #[serde(default)]
    pub settings: Option<ProviderSettings>,
    #[serde(default)]
    pub initial_prompt: Option<String>,
    #[serde(default)]
    pub command_id: Option<String>,
    /// Run the chat in a fresh Git worktree of the repository `cwd` is in.
    #[serde(default)]
    pub create_worktree: bool,
}

fn cmd_id_or_new(command_id: Option<String>) -> String {
    command_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| Uuid::new_v4().to_string())
}

pub async fn post_harness_thread(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateThreadReq>,
) -> impl IntoResponse {
    let cmd_id = cmd_id_or_new(req.command_id);
    match state
        .harness
        .create_thread_with_worktree(
            req.provider,
            req.cwd,
            req.resume_id,
            req.continue_from,
            req.settings,
            req.initial_prompt,
            req.create_worktree,
            &cmd_id,
        )
        .await
    {
        Ok(thread) => Json(thread).into_response(),
        Err(err) => stored_create_error(err),
    }
}

fn stored_create_error(err: String) -> axum::response::Response {
    let status = if err == "worktree_not_found" {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, Json(serde_json::json!({ "error": err }))).into_response()
}

fn git_error(err: String) -> axum::response::Response {
    let status = match err.as_str() {
        "worktree_not_found" => StatusCode::NOT_FOUND,
        "worktree_create_failed" | "worktree_remove_failed" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::BAD_REQUEST,
    };
    (status, Json(serde_json::json!({ "error": err }))).into_response()
}

/// `git` blocks, so it runs off the async workers.
async fn git_task<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(task)
        .await
        .unwrap_or_else(|_| Err("git_unavailable".into()))
}

#[derive(Deserialize)]
pub struct GitStatusQuery {
    #[serde(default)]
    pub cwd: String,
}

/// What Git knows about a folder. One outside any repository is an answer, not an error.
pub async fn get_harness_git_status(Query(q): Query<GitStatusQuery>) -> Json<GitStatusInfo> {
    let fallback = GitStatusInfo {
        is_git_repo: false,
        repo_root: None,
        branch: None,
        is_worktree: false,
        dirty_files: 0,
        dirty_files_known: None,
        has_commits: None,
        worktrees: Vec::new(),
    };
    if q.cwd.trim().is_empty() {
        return Json(fallback);
    }
    let status = git_task(move || Ok(harness::worktree::git_status(&q.cwd))).await;
    Json(status.unwrap_or(fallback))
}

#[derive(Deserialize)]
pub struct CreateWorktreeReq {
    pub cwd: String,
    #[serde(default)]
    pub name: Option<String>,
}

pub async fn post_harness_worktree(Json(req): Json<CreateWorktreeReq>) -> impl IntoResponse {
    let made =
        git_task(move || harness::worktree::create_worktree(&req.cwd, req.name.as_deref())).await;
    match made {
        Ok(worktree) => Json::<GitWorktreeInfo>(worktree).into_response(),
        Err(err) => git_error(err),
    }
}

#[derive(Deserialize)]
pub struct RemoveWorktreeReq {
    pub path: String,
}

/// Only a worktree inside a repository's `.nocap-worktrees/` is ever removed.
pub async fn delete_harness_worktree(Json(req): Json<RemoveWorktreeReq>) -> impl IntoResponse {
    match git_task(move || harness::worktree::remove_worktree(&req.path)).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(err) => git_error(err),
    }
}

fn harness_json<T: serde::Serialize>(
    result: Result<T, String>,
    error_status: StatusCode,
) -> axum::response::Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(error) => (error_status, Json(serde_json::json!({ "error": error }))).into_response(),
    }
}

fn harness_ack(result: Result<(), String>, error_status: StatusCode) -> axum::response::Response {
    harness_json(
        result.map(|()| serde_json::json!({ "ok": true })),
        error_status,
    )
}

pub async fn get_harness_thread_snapshot(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    harness_json(
        state
            .harness
            .get_snapshot(&id)
            .ok_or_else(|| "thread_not_found".into()),
        StatusCode::NOT_FOUND,
    )
}

/// Close a thread for good: stop its turn, release its CLI process and forget it.
pub async fn delete_harness_thread(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    harness_ack(state.harness.close_thread(&id).await, StatusCode::NOT_FOUND)
}

#[derive(Deserialize)]
pub struct SendTurnReq {
    pub prompt: String,
    #[serde(default)]
    pub settings: Option<ProviderSettings>,
    #[serde(default)]
    pub command_id: Option<String>,
    /// Images uploaded through `/harness/attachments`. The harness validates each path.
    #[serde(default)]
    pub attachments: Vec<AttachmentRef>,
}

pub async fn post_harness_turn(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<SendTurnReq>,
) -> impl IntoResponse {
    let cmd_id = cmd_id_or_new(req.command_id);
    let result = state
        .harness
        .send_turn_with_attachments(&id, &req.prompt, req.settings, &req.attachments, &cmd_id)
        .await
        .map(|receipt| {
            serde_json::json!({
                "ok": true,
                "thread_id": receipt.thread_id,
                "turn_id": receipt.turn_id,
            })
        });
    harness_json(result, StatusCode::BAD_REQUEST)
}

/// Run a command the provider executes natively, such as Codex `/compact` or `/fork`.
pub async fn post_harness_thread_command(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<ThreadCommandRequest>,
) -> impl IntoResponse {
    harness_json(
        state
            .harness
            .run_thread_command(&id, &req.command, req.argument.as_deref())
            .await,
        StatusCode::BAD_REQUEST,
    )
}

/// Ask beside the conversation. The answer is returned here and never joins the thread.
pub async fn post_harness_side_question(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<SideQuestionRequest>,
) -> impl IntoResponse {
    harness_json(
        state
            .harness
            .ask_side_question(&id, &req.question, &req.history)
            .await,
        StatusCode::BAD_REQUEST,
    )
}

#[derive(Deserialize)]
pub struct SteerTurnReq {
    pub expected_turn_id: String,
    pub prompt: String,
    #[serde(default)]
    pub command_id: Option<String>,
}

pub async fn post_harness_steer(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<SteerTurnReq>,
) -> impl IntoResponse {
    let cmd_id = cmd_id_or_new(req.command_id);
    harness_ack(
        state
            .harness
            .steer_turn(&id, &req.expected_turn_id, &req.prompt, &cmd_id)
            .await,
        StatusCode::BAD_REQUEST,
    )
}

#[derive(Deserialize, Default)]
pub struct InterruptTurnReq {
    #[serde(default)]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub command_id: Option<String>,
}

pub async fn post_harness_interrupt(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<InterruptTurnReq>,
) -> impl IntoResponse {
    let cmd_id = cmd_id_or_new(req.command_id);
    harness_ack(
        state
            .harness
            .interrupt_turn(&id, req.turn_id.as_deref(), &cmd_id)
            .await,
        StatusCode::BAD_REQUEST,
    )
}

#[derive(Deserialize)]
pub struct ShareThreadReq {
    #[serde(alias = "shared")]
    remote_shared: bool,
}

pub async fn patch_harness_share(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<ShareThreadReq>,
) -> impl IntoResponse {
    harness_json(
        state.harness.set_remote_shared(&id, req.remote_shared),
        StatusCode::NOT_FOUND,
    )
}

#[derive(Deserialize)]
pub struct UpdateSettingsReq {
    pub settings: ProviderSettings,
}

pub async fn patch_harness_settings(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateSettingsReq>,
) -> impl IntoResponse {
    harness_json(
        state.harness.update_settings(&id, req.settings).await,
        StatusCode::BAD_REQUEST,
    )
}

pub async fn post_harness_approval(
    State(state): State<Arc<AppState>>,
    Path(approval_id): Path<String>,
    Json(resolution): Json<ApprovalResolution>,
) -> impl IntoResponse {
    harness_ack(
        state.harness.resolve_approval(&approval_id, resolution),
        StatusCode::BAD_REQUEST,
    )
}

/// Where the gateway settings are saved: beside the paired-devices file.
fn remote_config_path(state: &AppState) -> Option<PathBuf> {
    let dir = state.store.store_path().parent()?;
    Some(dir.join(remote::REMOTE_CONFIG_FILE))
}

fn save_remote_config(path: &FsPath, config: &RemoteConfig) -> Result<(), String> {
    crate::store::write_json_atomic_0600(path, config)
}

/// Record that the user turned the gateway off, keeping the address it last used.
/// If that cannot be written the file is removed instead: a stale `enabled: true`
/// would bring the gateway back against the user's wish.
fn save_remote_disabled(path: &FsPath) {
    let Some(mut config) = RemoteConfig::load(path) else {
        return;
    };
    config.enabled = false;
    if save_remote_config(path, &config).is_err() && std::fs::remove_file(path).is_err() {
        tracing::error!("could not save that the remote gateway is disabled");
    }
}

/// Keep the gateway matching its saved settings for the life of the process: restore
/// it after a restart and bring it back when its listener or tunnel dies. Holding only
/// a weak reference, it ends by itself once the app state is gone.
pub fn spawn_remote_supervisor(state: &Arc<AppState>) -> Option<tokio::task::JoinHandle<()>> {
    let path = remote_config_path(state)?;
    let gateway = state.remote.clone();
    let weak = Arc::downgrade(state);
    let bridge = move || weak.upgrade().map(|state| remote_bridge(&state));
    Some(tokio::spawn(remote::supervise(gateway, path, bridge)))
}

/// Bring the gateway back at once if the saved settings want it and it is down, and
/// have a live Tailscale route verified now. Does nothing for a disabled gateway.
async fn ensure_remote(
    gateway: &remote::RemoteGateway,
    config_path: Option<&FsPath>,
    bridge: impl FnOnce() -> Arc<dyn RemoteBridge>,
) -> Result<RemoteStatus, String> {
    match config_path.and_then(RemoteConfig::load) {
        Some(config) if config.enabled => gateway.ensure(&config, bridge()).await,
        _ if gateway.is_enabled() => gateway.ensure(&RemoteConfig { enabled: true, ..Default::default() }, bridge()).await,
        _ => Ok(gateway.status()),
    }
}

/// `POST /api/remote/ensure`: called by the Mac app when it wakes from sleep.
pub async fn post_remote_ensure(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let path = remote_config_path(&state);
    match ensure_remote(&state.remote, path.as_deref(), || remote_bridge(&state)).await {
        Ok(status) => Json(status).into_response(),
        Err(err) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": err })),
        )
            .into_response(),
    }
}

pub async fn get_remote_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.remote.status())
}

#[derive(Deserialize, Default)]
pub struct EnableRemoteReq {
    #[serde(default)]
    pub bind_addr: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub tunnel: Option<String>,
}

fn record_settings_result(status: &mut RemoteStatus, saved: Result<(), String>) {
    if let Err(err) = saved {
        tracing::warn!("remote gateway settings were not saved ({err})");
        let warning = "Remote gateway settings were not saved";
        status.last_error = Some(match status.last_error.take() {
            Some(previous) => format!("{previous}. {warning}"),
            None => warning.into(),
        });
    }
}

async fn save_enabled_remote(
    gateway: &remote::RemoteGateway,
    generation: u64,
    mut status: RemoteStatus,
    path: Option<PathBuf>,
    config: &RemoteConfig,
) -> RemoteStatus {
    let current_generation = gateway.disable_generation.lock().await;
    if *current_generation != generation || !status.enabled {
        return gateway.status();
    }
    let saved = path
        .ok_or_else(|| "no settings directory".to_owned())
        .and_then(|path| save_remote_config(&path, config));
    record_settings_result(&mut status, saved);
    status
}

pub async fn post_remote_enable(
    State(state): State<Arc<AppState>>,
    Json(req): Json<EnableRemoteReq>,
) -> impl IntoResponse {
    let bind_addr = req
        .bind_addr
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    let port = req.port.unwrap_or(4748);
    let mode = match req.tunnel.as_deref().map(remote::TunnelMode::parse) {
        None => Ok(remote::TunnelMode::None),
        Some(mode) => mode,
    };
    let generation = *state.remote.disable_generation.lock().await;
    let result = match mode {
        Ok(mode) => {
            let (gateway, bridge) = (&state.remote, remote_bridge(&state));
            let started = match mode {
                remote::TunnelMode::None => gateway.start(bind_addr.clone(), port, bridge).await,
                _ => {
                    gateway
                        .start_with_tunnel(bind_addr.clone(), port, bridge, mode)
                        .await
                }
            };
            started.map(|status| (status, mode))
        }
        Err(err) => Err(err),
    };
    match result {
        Ok((status, mode)) => {
            // Saved as requested (not as bound), so a restart asks for the same thing.
            let config = RemoteConfig {
                enabled: true,
                bind_addr,
                port,
                tunnel: mode.name().to_owned(),
            };
            Json(
                save_enabled_remote(
                    &state.remote,
                    generation,
                    status,
                    remote_config_path(&state),
                    &config,
                )
                .await,
            )
            .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": err })),
        )
            .into_response(),
    }
}

pub async fn post_remote_disable(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(
        state
            .remote
            .stop_after(|| {
                // Save before stopping, so the supervisor never mistakes this for a crash.
                if let Some(path) = remote_config_path(&state) {
                    save_remote_disabled(&path);
                }
            })
            .await,
    )
}

#[derive(Deserialize, Default)]
pub struct CreatePairingReq {
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
    #[serde(default)]
    pub allow_loopback: bool,
    #[serde(default)]
    pub allow_write: Option<bool>,
    #[serde(default)]
    pub allow_approvals: Option<bool>,
}

pub async fn post_remote_pairing(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreatePairingReq>,
) -> impl IntoResponse {
    let explicit = req
        .endpoint
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let mut status = state.remote.status();
    let managed_tunnel = matches!(
        status.tunnel_mode.as_deref(),
        Some("cloudflare" | "tailscale_serve")
    );
    if explicit.is_none()
        && status.enabled
        && status.tunnel_mode.as_deref() == Some("cloudflare")
        && status.tunnel_url.is_none()
    {
        let _ = state.remote.ensure_tunnel_ready().await;
        status = state.remote.status();
    }
    if explicit.is_none() && status.enabled && managed_tunnel && status.tunnel_url.is_none() {
        let err = status
            .last_error
            .unwrap_or_else(|| remote::TUNNEL_NOT_READY.to_owned());
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": err})),
        )
            .into_response();
    }
    let endpoint = explicit
        .or(status.tunnel_url)
        .or(status.suggested_endpoint)
        .unwrap_or_else(|| {
            let host = status.bind_address;
            if host.contains(':') {
                format!("http://[{host}]:{}", status.port)
            } else {
                format!("http://{host}:{}", status.port)
            }
        });
    let ttl_secs = req.ttl_secs.unwrap_or(300).clamp(30, 900);
    let allow_write = req.allow_write.unwrap_or(false);
    let allow_approvals = req.allow_approvals.unwrap_or(false);
    match state
        .remote
        .create_pairing(
            &endpoint,
            req.allow_loopback,
            ttl_secs,
            allow_write,
            allow_approvals,
        )
        .await
    {
        Ok(invite) => Json(invite).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": err})),
        )
            .into_response(),
    }
}

pub async fn delete_remote_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> impl IntoResponse {
    let ok = state.remote.auth.revoke_device(&device_id);
    let status = state.remote.status();
    Json(serde_json::json!({ "ok": ok, "status": status }))
}

/// Edit a paired device's scopes in place. The device keeps its token, and its open
/// socket and next request act under the new scopes straight away.
pub async fn patch_remote_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Json(scopes): Json<remote::router::DeviceScopes>,
) -> impl IntoResponse {
    remote::router::patch_device_scopes(state.remote.auth.clone(), device_id, scopes).await
}

pub async fn api_not_found() -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": "endpoint not found" })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::SessionSummary;

    fn session(id: &str, resume_id: Option<&str>, provider: models::ProviderKind) -> SessionSummary {
        SessionSummary {
            id: id.into(),
            resume_id: resume_id.map(str::to_owned),
            provider,
            provider_name: "fixture".into(),
            title: format!("title {id}"),
            project: Some("project".into()),
            cwd: Some("/work".into()),
            last_user_message: Some("private user text".into()),
            last_assistant_message: Some("private assistant text".into()),
            updated_at: chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
            status: "idle".into(),
            message_count: 3,
            model: Some("m".into()),
            native_app: "fixture".into(),
            profile_label: None,
            is_background_worker: false,
            turn_completed: true,
            cli_resumable: true,
            live_activity: None,
        }
    }

    fn message(role: &str, text: &str) -> crate::sessions::SessionMessage {
        crate::sessions::SessionMessage {
            role: role.into(),
            text: text.into(),
            timestamp: None,
            model: None,
        }
    }

    fn detail(
        summary: SessionSummary,
        messages: Vec<crate::sessions::SessionMessage>,
    ) -> crate::sessions::SessionDetail {
        crate::sessions::SessionDetail {
            summary,
            messages,
            active_run: false,
            last_run_error: None,
        }
    }

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nocap-chat-api-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    fn project_recent_sessions(
        sessions: Vec<SessionSummary>, may_resume: impl Fn(Provider, &str) -> bool,
    ) -> Vec<RemoteRecentSession> {
        let candidates: Vec<_> = sessions.into_iter().filter_map(project_recent_session).collect();
        balanced_recent_sessions(&candidates, may_resume)
    }

    #[test]
    fn mobile_start_rejections_include_the_public_reason_only() {
        use crate::Start5hError;
        for error in [
            Start5hError::Rejected("fixture rejection"),
            Start5hError::Unconfirmed,
        ] {
            let expected = error.message().to_owned();
            let reply = remote_start_5h_error(error).unwrap();
            assert!(!reply.ok);
            assert_eq!(reply.message, Some(expected));
            assert!(reply.quotas.is_none());
        }
        assert_eq!(
            remote_start_5h_error(Start5hError::AccountNotFound).unwrap_err(),
            "account_not_found"
        );
        assert_eq!(
            remote_start_5h_error(Start5hError::Provider("private fixture".into())).unwrap_err(),
            "start_failed"
        );
    }

    #[test]
    fn weekly_only_card_never_advertises_a_legacy_manual_session_as_startable() {
        use crate::{advisor, models::*};
        let account: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":"weekly-only", "provider":"claude", "source":"manual", "enabled":true,
            "label":"Fixture", "plan":"Ultra",
            "windows":[{"id":"manual-session","label":"Session (5h)","window_seconds":18000,"remaining_percent":100.0}]
        })).unwrap();
        let snapshot = PersistedStore {
            accounts: vec![account],
            ..Default::default()
        };
        let dash = advisor::build_dashboard(&snapshot, NewsSnapshot::default(), "en");
        let quotas = quota_projection::project(&snapshot, dash, Default::default(), None);
        assert!(quotas.accounts[0].startable_window_ids.is_empty());
    }

    #[test]
    fn remote_quotas_alerts_private_fields_and_monthly_baseline() {
        use crate::{advisor, analytics, models::*};
        use serde_json::json;
        let expires = chrono::Utc::now() + chrono::Duration::days(2);
        let account: AccountRecord = serde_json::from_value(json!({
            "id":"work-id", "provider":"claude", "source":"o_auth", "enabled":true,
            "label":"Work Team fixture@example.invalid", "email":"fixture@example.invalid",
            "preferred_browser":"private-browser", "last_error":"private-http-error",
            "credentials":{"access_token":"private-access","refresh_token":"private-refresh"},
            "windows":[{"id":"session","label":"Session (5h)","window_seconds":18000,
                "remaining_percent":100.0,"extra_note":"private-window-note"}],
            "api_banked_resets":[{"id":"claude-ce-private-grant-0","grant_id":"private-grant",
                "label":"Banked Reset","expires_at":expires,"source":"claude_api"}]
        }))
        .unwrap();
        let snapshot = PersistedStore {
            accounts: vec![account],
            ..Default::default()
        };
        let news: NewsSnapshot = serde_json::from_value(json!({
            "feed_items":[{"id":"news-id","source":"private-feed","author":"private-author",
                "title":"private-feed","text":"private-feed","kind":"official","is_reset_signal":true}],
            "upcoming_resets":[{"id":"scheduled","provider":"claude","author":"private-author",
                "summary":"private-scheduled-copy","target_at":expires,"confidence":90,"signal_type":"official"}]
        })).unwrap();
        let mut dash = advisor::build_dashboard(
            &snapshot,
            quota_projection::dashboard_news(news, "en"),
            "en",
        );
        let mut noise = dash.timeline[0].clone();
        noise.kind = "news".into();
        noise.title = "private-feed".into();
        dash.timeline.push(noise);
        let usage = analytics::UsageAnalytics {
            range: "90d".into(),
            overall_utilization_pct: Some(42.0),
            total_utilized_usd: 90.0,
            daily_14d: vec![analytics::DailySpendBucket {
                date: "2026-10-19".into(),
                tokens: 123,
                api_usd: 2.0,
            }],
            ..Default::default()
        };
        let baseline = analytics::UsageAnalytics {
            overall_utilization_pct: Some(75.0),
            total_utilized_usd: 30.0,
            ..Default::default()
        };
        let quotas = quota_projection::project(&snapshot, dash, usage, Some(&baseline));
        let json = serde_json::to_string(&quotas).unwrap();
        for forbidden in [
            "private-",
            "fixture@example.invalid",
            "grant_id",
            "preferred_browser",
            "last_error",
            "access_token",
            "refresh_token",
            "feed_items",
            "\"email\"",
            "\"credentials\"",
        ] {
            assert!(!json.contains(forbidden), "leaked {forbidden}");
        }
        assert_eq!(quotas.accounts[0].label, "Work Team fi•••");
        assert!(quotas.accounts[0].sync_failed && quotas.accounts[0].has_credentials);
        assert_eq!(quotas.accounts[0].banked_resets.len(), 1);
        assert_eq!(quotas.accounts[0].startable_window_ids, ["session"]);
        assert!(
            quotas
                .timeline
                .iter()
                .any(|event| event.kind == "banked_expiry")
        );
        assert!(
            quotas
                .timeline
                .iter()
                .any(|event| event.kind == "global_reset")
        );
        assert_eq!(quotas.monthly_utilized_usd, Some(30.0));
        assert_eq!(quotas.monthly_utilization_pct, Some(75.0));
        let analytics = quotas.analytics.unwrap();
        assert_eq!(analytics.total_utilized_usd, Some(90.0));
        assert_eq!(analytics.chart_buckets[0].label, "10-19");
        assert_eq!(analytics.chart_buckets[0].granularity, "day");
    }

    #[test]
    fn recent_sessions_expose_only_resumable_shared_metadata() {
        use models::ProviderKind::{Antigravity, Claude, Codex};
        let mut worker = session("worker", Some("worker-1"), Claude);
        worker.is_background_worker = true;
        // A conversation only the Antigravity desktop app holds: listed, flagged.
        let mut desktop_only = session("e", Some("conv_1"), Antigravity);
        desktop_only.cli_resumable = false;
        desktop_only.last_assistant_message = None;
        desktop_only.last_user_message = Some(format!("line one\n\n  {}", "가".repeat(400)));
        let mut sessions = vec![
            session("a", Some("0199-abc"), Codex),
            session("b", Some("--dangerously-skip-permissions"), Claude),
            session("c", None, Claude),
            worker,
            session("d", Some("unshared"), Claude),
            desktop_only,
            session("f", Some("claude-1"), Claude),
        ];
        sessions.extend((0..120).map(|i| session(&format!("n{i}"), Some("many"), Codex)));
        let projected = project_recent_sessions(sessions, |provider, id| {
            !(provider == Provider::Claude && id == "unshared")
        });
        assert_eq!(projected.len(), RECENT_SESSIONS);
        assert_eq!(RECENT_SESSIONS, 90);
        let ids: Vec<_> = projected.iter().take(4).map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["a", "e", "f", "n0"]);
        // Every provider the lister balanced in survives the projection.
        let providers: Vec<_> = projected.iter().take(3).map(|s| s.provider).collect();
        assert_eq!(
            providers,
            [Provider::Codex, Provider::Antigravity, Provider::Claude]
        );
        assert_eq!(
            projected[0],
            RemoteRecentSession {
                id: "a".into(),
                provider: Provider::Codex,
                title: "title a".into(),
                cwd: Some("/work".into()),
                project: Some("project".into()),
                model: Some("m".into()),
                updated_at: Some("2023-11-14T22:13:20+00:00".into()),
                resume_id: "0199-abc".into(),
                cli_resumable: true,
                message_count: 3,
                preview: Some("private assistant text".into()),
                status: "idle".into(),
                live_activity: None,
            }
        );
        let desktop_only = &projected[1];
        assert!(!desktop_only.cli_resumable);
        assert_eq!(desktop_only.project.as_deref(), Some("project"));
        let preview = desktop_only.preview.as_deref().unwrap();
        assert!(preview.starts_with("line one 가"));
        assert_eq!(preview.chars().count(), PREVIEW_CHARS + 1);
        let wire = serde_json::to_value(&projected).unwrap();
        assert_eq!(wire[0]["cli_resumable"], true);
        assert_eq!(wire[1]["cli_resumable"], false);
        assert_eq!(wire[1]["project"], "project");
        assert_eq!(wire[0]["message_count"], 3);
    }

    #[test]
    fn visibility_precedes_provider_shares_and_unused_slots_are_filled() {
        use models::ProviderKind::{Antigravity, Claude, Codex};
        let sessions = [Codex, Claude, Antigravity].into_iter().flat_map(|kind| {
            (0..90).map(move |i| session(&i.to_string(), Some(if i < 40 { "hidden" } else { "visible" }), kind))
        }).collect();
        let visible = project_recent_sessions(sessions, |_, id| id == "visible");
        for provider in [Provider::Codex, Provider::Claude, Provider::Antigravity] {
            assert_eq!(visible.iter().filter(|s| s.provider == provider).count(), 30);
        }
    }

    #[test]
    fn workspace_dedup_preserves_the_first_unicode_spelling() {
        let paths = ["/work/e\u{301}/\u{1100}\u{1161}", "/work/é/가", "/work/É/가"];
        let listed = paths.iter().map(|path| {
            let mut s = session("id", Some("id"), models::ProviderKind::Claude);
            s.cwd = Some((*path).to_owned());
            s
        }).collect();
        let projected = project_recent_cwds(&project_recent_sessions(listed, |_, _| true));
        assert_eq!(projected.iter().map(|w| w.path.as_str()).collect::<Vec<_>>(), [paths[0], paths[2]]);
    }

    #[test]
    fn recent_cwds_are_distinct_folders_in_recency_order() {
        use models::ProviderKind::{Antigravity, Claude, Codex};
        let mut app = session("a", Some("a-1"), Claude);
        app.cwd = Some("/work/app/".into());
        app.project = None;
        let mut again = session("b", Some("b-1"), Codex);
        again.cwd = Some("/work/app".into());
        let mut nowhere = session("c", Some("c-1"), Antigravity);
        nowhere.cwd = None;
        let mut hidden = session("d", Some("unshared"), Codex);
        hidden.cwd = Some("/secret".into());
        let mut site = session("e", Some("e-1"), Codex);
        site.cwd = Some("/work/site".into());
        site.project = Some("Site".into());
        let visible = project_recent_sessions(vec![app, again, nowhere, hidden, site], |_, id| {
            id != "unshared"
        });
        assert_eq!(
            project_recent_cwds(&visible),
            [
                RecentWorkspace {
                    path: "/work/app".into(),
                    project: "app".into(),
                    provider: Provider::Claude,
                },
                RecentWorkspace {
                    path: "/work/site".into(),
                    project: "Site".into(),
                    provider: Provider::Codex,
                },
            ]
        );
        let many: Vec<_> = (0..60)
            .map(|i| {
                let mut s = session(&format!("s{i}"), Some("id"), Codex);
                s.cwd = Some(format!("/work/{i}"));
                s
            })
            .collect();
        let many = project_recent_sessions(many, |_, _| true);
        assert_eq!(project_recent_cwds(&many).len(), RECENT_WORKSPACES);
    }

    #[tokio::test]
    async fn recent_sessions_are_listed_from_disk_once_per_ttl() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = RecentCache::default();
        let listings = Arc::new(AtomicUsize::new(0));
        let list = || {
            let listings = listings.clone();
            move || {
                listings.fetch_add(1, Ordering::SeqCst);
                vec![session("a", Some("a-1"), models::ProviderKind::Codex)]
            }
        };
        // A bootstrap asks for sessions and folders together: still one listing.
        let (first, second) = tokio::join!(cache.get(list()), cache.get(list()));
        assert_eq!((first.len(), second.len()), (1, 1));
        for _ in 0..5 {
            assert_eq!(cache.get(list()).await[0].id, "a");
        }
        assert_eq!(listings.load(Ordering::SeqCst), 1);
        // Once the entry is older than the TTL the files are read again.
        let stale = Instant::now().checked_sub(RECENT_SESSIONS_TTL).unwrap();
        cache.0.lock().await.as_mut().unwrap().0 = stale;
        cache.get(list()).await;
        assert_eq!(listings.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn transcripts_are_read_only_bounded_and_hide_private_sessions() {
        use models::ProviderKind::{Antigravity, Claude};
        let mut summary = session("conv", Some("conv"), Antigravity);
        summary.cli_resumable = false;
        let mut messages = vec![
            message("user", "first question"),
            message("assistant", "   "),
            message("assistant", &"x".repeat(TRANSCRIPT_MESSAGE_CHARS + 50)),
        ];
        messages[0].timestamp = Some("2026-12-05T01:02:03Z".into());
        let transcript = project_transcript(detail(summary, messages), |_, _| true).unwrap();
        assert_eq!(
            (transcript.id.as_str(), transcript.provider),
            ("conv", Provider::Antigravity)
        );
        assert!(!transcript.cli_resumable);
        assert_eq!(transcript.project.as_deref(), Some("project"));
        assert_eq!(transcript.items.len(), 2);
        let (question, answer) = (&transcript.items[0], &transcript.items[1]);
        assert_eq!((question.role, question.kind), (ChatRole::User, ChatItemKind::Message));
        assert_eq!(question.text, "first question");
        assert_eq!(question.timestamp, "2026-12-05T01:02:03Z");
        assert_eq!(answer.role, ChatRole::Assistant);
        assert_eq!(answer.id, "conv-2");
        assert_eq!(answer.text.chars().count(), TRANSCRIPT_MESSAGE_CHARS + 1);
        assert_eq!(answer.timestamp, "2023-11-14T22:13:20+00:00");

        // Only the newest messages of a long session are sent.
        let long = (0..TRANSCRIPT_MESSAGES + 30)
            .map(|i| message("user", &format!("m{i}")))
            .collect();
        let long = project_transcript(detail(session("l", Some("l"), Claude), long), |_, _| true)
            .unwrap();
        assert_eq!(long.items.len(), TRANSCRIPT_MESSAGES);
        assert_eq!(long.items[0].text, "m30");

        // A background worker and an unshared session answer like an unknown ID.
        let mut worker = session("w", Some("w"), Claude);
        worker.is_background_worker = true;
        let worker = detail(worker, vec![message("user", "secret")]);
        assert_eq!(project_transcript(worker, |_, _| true), Err("not_found".into()));
        let unshared = detail(session("u", Some("u"), Claude), vec![message("user", "secret")]);
        assert_eq!(project_transcript(unshared, |_, _| false), Err("not_found".into()));
    }

    #[test]
    fn create_thread_request_deserializes_optional_continue_from() {
        let request: CreateThreadReq = serde_json::from_value(serde_json::json!({
            "provider": "antigravity",
            "continue_from": {"provider": "antigravity", "session_id": "conv_1"},
            "initial_prompt": "keep going"
        }))
        .unwrap();
        assert_eq!(
            request.continue_from,
            Some(ContinueFrom {
                provider: Provider::Antigravity,
                session_id: "conv_1".into(),
            })
        );
        let plain: CreateThreadReq =
            serde_json::from_value(serde_json::json!({"provider": "codex"})).unwrap();
        assert_eq!(plain.continue_from, None);
    }

    #[tokio::test]
    async fn cancelled_enable_preserves_disabled_settings() {
        let dir = temp_dir();
        let path = dir.join(remote::REMOTE_CONFIG_FILE);
        let gateway = remote::RemoteGateway::default();
        let generation = *gateway.disable_generation.lock().await;
        let config = RemoteConfig {
            enabled: true,
            ..Default::default()
        };
        let mut status = gateway.status();
        save_enabled_remote(
            &gateway,
            generation,
            status.clone(),
            Some(path.clone()),
            &config,
        )
        .await;
        assert!(!path.exists());

        status.enabled = true;
        save_enabled_remote(
            &gateway,
            generation,
            status.clone(),
            Some(path.clone()),
            &config,
        )
        .await;
        assert!(RemoteConfig::load(&path).unwrap().enabled);
        gateway.stop_after(|| save_remote_disabled(&path)).await;
        // A probe could have taken its status snapshot before stop finished.
        save_enabled_remote(&gateway, generation, status, Some(path.clone()), &config).await;
        assert!(!RemoteConfig::load(&path).unwrap().enabled);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_settings_save_is_visible_and_preserves_the_tunnel_warning() {
        let mut status = remote::RemoteGateway::default().status();
        status.last_error = Some("waiting for tunnel".into());
        let dir = temp_dir();
        let saved = save_remote_config(&dir, &RemoteConfig::default());
        record_settings_result(&mut status, saved);
        assert_eq!(status.last_error.as_deref(), Some("waiting for tunnel. Remote gateway settings were not saved"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn worktree_errors_distinguish_bad_input_from_checkout_failures() {
        for code in ["not_a_git_repo", "git_repo_has_no_commits", "cwd_not_found"] {
            assert_eq!(git_error(code.into()).status(), StatusCode::BAD_REQUEST);
        }
        assert_eq!(git_error("worktree_create_failed".into()).status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(stored_create_error("worktree_create_failed".into()).status(), StatusCode::BAD_REQUEST);
        assert_eq!(stored_create_error("worktree_not_found".into()).status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn remote_config_round_trips_atomically_with_owner_only_access() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir();
        let path = dir.join(remote::REMOTE_CONFIG_FILE);
        assert_eq!(RemoteConfig::load(&path), None);
        // Disabling a gateway that was never enabled writes nothing.
        save_remote_disabled(&path);
        assert!(!path.exists());

        let config = RemoteConfig {
            enabled: true,
            bind_addr: "127.0.0.1".into(),
            port: 4748,
            tunnel: remote::TunnelMode::TailscaleServe.name().into(),
        };
        save_remote_config(&path, &config).unwrap();
        assert_eq!(RemoteConfig::load(&path), Some(config.clone()));
        assert!(config.tunnel_mode().is_ok());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // Nothing but the settings file is left behind.
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [remote::REMOTE_CONFIG_FILE]);

        // An explicit disable keeps the address and tunnel for the next enable.
        save_remote_disabled(&path);
        let disabled = RemoteConfig::load(&path).unwrap();
        assert_eq!(
            disabled,
            RemoteConfig {
                enabled: false,
                ..config
            }
        );
        // A damaged file restores nothing rather than guessing.
        std::fs::write(&path, "{").unwrap();
        assert_eq!(RemoteConfig::load(&path), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    struct NoBridge;
    impl RemoteBridge for NoBridge {
        fn capabilities(&self) -> BridgeFuture<'_, Vec<ProviderCapabilities>> {
            Box::pin(async { Vec::new() })
        }
        fn cook_order(&self) -> BridgeFuture<'_, Vec<CookOrderProjection>> {
            Box::pin(async { Vec::new() })
        }
        fn list_threads(&self) -> BridgeFuture<'_, Vec<HarnessThreadSummary>> {
            Box::pin(async { Vec::new() })
        }
        fn get_snapshot(&self, _: String) -> BridgeFuture<'_, Option<ThreadSnapshot>> {
            Box::pin(async { None })
        }
        fn create_thread(
            &self,
            _: AuthenticatedDevice,
            _: Provider,
            _: Option<String>,
            _: Option<String>,
            _: Option<ProviderSettings>,
            _: Option<String>,
            _: String,
        ) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> {
            Box::pin(async { Err("unsupported".into()) })
        }
        fn send_turn(
            &self,
            _: AuthenticatedDevice,
            _: String,
            _: String,
            _: Option<ProviderSettings>,
            _: String,
        ) -> BridgeFuture<'_, Result<Option<String>, String>> {
            Box::pin(async { Err("unsupported".into()) })
        }
        fn steer_turn(
            &self,
            _: AuthenticatedDevice,
            _: String,
            _: String,
            _: String,
            _: String,
        ) -> BridgeFuture<'_, Result<(), String>> {
            Box::pin(async { Err("unsupported".into()) })
        }
        fn interrupt_turn(
            &self,
            _: AuthenticatedDevice,
            _: String,
            _: Option<String>,
            _: String,
        ) -> BridgeFuture<'_, Result<(), String>> {
            Box::pin(async { Err("unsupported".into()) })
        }
        fn resolve_approval(
            &self,
            _: AuthenticatedDevice,
            _: String,
            _: ApprovalResolution,
        ) -> BridgeFuture<'_, Result<(), String>> {
            Box::pin(async { Err("unsupported".into()) })
        }
        fn activate_codex_account(&self, _: String) -> BridgeFuture<'_, Result<String, String>> {
            Box::pin(async { Err("unsupported".into()) })
        }
        fn handle_ws(
            &self,
            _: WebSocket,
            _: AuthenticatedDevice,
            _: broadcast::Receiver<String>,
        ) -> BridgeFuture<'_, ()> {
            Box::pin(async {})
        }
    }

    #[tokio::test]
    async fn remote_http_turn_rejects_nonempty_attachments_before_dispatch() {
        use axum::{
            body::{Body, to_bytes},
            extract::Request,
        };
        async fn dispatch<S: axum::ServiceExt<Request>>(mut router: S, req: Request) -> S::Response
        where
            S::Error: std::fmt::Debug,
        {
            router.call(req).await.unwrap()
        }

        let auth = remote::RemoteAuthStore::new();
        let invite = auth.create_invite("https://fixture.invalid", 60, true, false);
        let phone = auth.redeem_invite(&invite.code, "Phone").unwrap();
        let router = remote::build_remote_router(auth, Arc::new(NoBridge));
        for (attachments, expected) in [
            (None, StatusCode::CONFLICT),
            (Some(serde_json::json!(null)), StatusCode::CONFLICT),
            (Some(serde_json::json!([])), StatusCode::CONFLICT),
            (
                Some(serde_json::json!([{"id": "fixture"}])),
                StatusCode::BAD_REQUEST,
            ),
        ] {
            let mut body = serde_json::json!({"prompt": "hello", "command_id": "fixture"});
            if let Some(items) = attachments {
                body["attachments"] = items;
            }
            let req = Request::post("/api/remote/threads/fixture/turns")
                .header("authorization", format!("Bearer {}", phone.bearer_token))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let reply = dispatch(router.clone(), req).await;
            assert_eq!(reply.status(), expected);
            if expected == StatusCode::BAD_REQUEST {
                let bytes = to_bytes(reply.into_body(), 1024).await.unwrap();
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                    serde_json::json!({"error": "attachments_unsupported"})
                );
            }
        }
    }

    #[tokio::test]
    async fn ensure_restarts_a_gateway_that_is_enabled_but_down() {
        let dir = temp_dir();
        let path = dir.join(remote::REMOTE_CONFIG_FILE);
        let gateway = remote::RemoteGateway::new(remote::RemoteAuthStore::new());
        let bridge = || -> Arc<dyn RemoteBridge> { Arc::new(NoBridge) };
        let ensure = || ensure_remote(&gateway, Some(&path), bridge);

        // Never enabled, or explicitly disabled: nothing is started.
        assert!(!ensure().await.unwrap().enabled);
        assert!(!ensure_remote(&gateway, None, bridge).await.unwrap().enabled);
        let mut config = RemoteConfig {
            enabled: false,
            bind_addr: "127.0.0.1".into(),
            port: 0,
            tunnel: remote::TunnelMode::None.name().into(),
        };
        save_remote_config(&path, &config).unwrap();
        assert!(!ensure().await.unwrap().enabled);

        // Enabled but down, as after the listener died during sleep: started at once.
        config.enabled = true;
        save_remote_config(&path, &config).unwrap();
        let status = ensure().await.unwrap();
        assert!(status.enabled && status.listening);
        // Already up: the same listener keeps serving.
        assert_eq!(ensure().await.unwrap().port, status.port);

        // A process shutdown stops the listener and leaves the saved settings alone.
        gateway.stop().await;
        assert!(!gateway.is_enabled());
        assert_eq!(RemoteConfig::load(&path), Some(config));
        assert!(ensure().await.unwrap().enabled);
        gateway.stop().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_desktop_router_serves_the_remote_persistence_routes() {
        let main = include_str!("main.rs");
        for wiring in [
            r#".route("/remote/enable", post(chat_api::post_remote_enable))"#,
            r#".route("/remote/disable", post(chat_api::post_remote_disable))"#,
            r#".route("/remote/ensure", post(chat_api::post_remote_ensure))"#,
            "chat_api::spawn_remote_supervisor(&state)",
        ] {
            assert!(main.contains(wiring), "main.rs is missing {wiring}");
        }
    }
}
