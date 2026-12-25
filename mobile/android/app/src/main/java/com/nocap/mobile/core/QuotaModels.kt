package com.nocap.mobile.core

import kotlin.math.roundToInt
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

@Serializable
data class AlertCursor(
    @SerialName("stream_id") val streamId: String,
    val seq: ULong,
)

@Serializable
enum class MobileAlertCategory {
    @SerialName("session_done") SessionDone,
    @SerialName("approval_needed") ApprovalNeeded,
    @SerialName("quota_reset") QuotaReset,
}

@Serializable
data class MobileAlertTarget(
    val kind: String, // "thread" | "inbox" | "quotas" | "bots"
    @SerialName("thread_id") val threadId: String? = null,
    @SerialName("thread_epoch") val threadEpoch: String? = null,
    @SerialName("approval_id") val approvalId: String? = null,
    @SerialName("bot_id") val botId: String? = null,
    @SerialName("needs_you_id") val needsYouId: String? = null,
)

@Serializable
data class MobileAlert(
    @SerialName("stream_id") val streamId: String,
    val seq: ULong,
    val id: String,
    @SerialName("created_at_ms") val createdAtMs: Long,
    val category: MobileAlertCategory,
    val provider: Provider? = null,
    val title: String,
    val body: String,
    val target: MobileAlertTarget,
)

@Serializable
data class QuotasReply(
    val ok: Boolean = false,
    val error: String? = null,
    val quotas: RemoteQuotas? = null,
)

@Serializable
data class RemoteActionReply(
    val ok: Boolean = false,
    val error: String? = null,
    val message: String? = null,
    val quotas: RemoteQuotas? = null,
)

@Serializable
data class RemoteDashboardSummary(
    @SerialName("total_accounts") val totalAccounts: Int = 0,
    @SerialName("total_banked_resets") val totalBankedResets: Int = 0,
    @SerialName("expiring_banked_resets_72h") val expiringBankedResets72h: Int = 0,
    @SerialName("expiring_banked_resets_7d") val expiringBankedResets7d: Int = 0,
    @SerialName("upcoming_renewals_7d") val upcomingRenewals7d: Int = 0,
    @SerialName("ending_subscriptions_7d") val endingSubscriptions7d: Int = 0,
    @SerialName("ending_subscriptions_14d") val endingSubscriptions14d: Int = 0,
    @SerialName("total_remaining_tokens") val totalRemainingTokens: ULong = 0uL,
    @SerialName("total_banked_tokens") val totalBankedTokens: ULong = 0uL,
    @SerialName("total_available_tokens") val totalAvailableTokens: ULong = 0uL,
    @SerialName("total_remaining_weekly_value_usd") val totalRemainingWeeklyValueUsd: Double = 0.0,
    @SerialName("total_available_value_usd") val totalAvailableValueUsd: Double = 0.0,
    @SerialName("monthly_cost_krw") val monthlyCostKrw: Double = 0.0,
    @SerialName("monthly_cost_usd") val monthlyCostUsd: Double = 0.0,
)

@Serializable
data class RemoteBurnRecommendation(
    val rank: Int,
    @SerialName("account_id") val accountId: String,
    val provider: Provider,
    @SerialName("provider_name") val providerName: String,
    val label: String,
    @SerialName("tier_label") val tierLabel: String,
    val score: Double = 0.0,
    val urgency: String = "normal",
    val headline: String = "",
    @SerialName("action_tip") val actionTip: String = "",
    val reasons: List<String> = emptyList(),
    @SerialName("session_remaining") val sessionRemaining: Double? = null,
    @SerialName("weekly_remaining") val weeklyRemaining: Double? = null,
    @SerialName("remaining_weekly_tokens") val remainingWeeklyTokens: ULong? = null,
    @SerialName("total_available_tokens") val totalAvailableTokens: ULong? = null,
    @SerialName("remaining_weekly_value_usd") val remainingWeeklyValueUsd: Double? = null,
    @SerialName("total_available_value_usd") val totalAvailableValueUsd: Double? = null,
    @SerialName("banked_count") val bankedCount: Int = 0,
    @SerialName("earliest_banked_expiry_hours") val earliestBankedExpiryHours: Double? = null,
    @SerialName("renewal_days_left") val renewalDaysLeft: Long? = null,
    @SerialName("auto_renew") val autoRenew: Boolean = true,
    @SerialName("subscription_cutoff_risk") val subscriptionCutoffRisk: Boolean = false,
    @SerialName("surviving_banked_count") val survivingBankedCount: Int = 0,
    @SerialName("session_5h_mode") val session5hMode: String? = null,
    @SerialName("protected_pct") val protectedPct: Double = 0.0,
    @SerialName("eligible_remaining_pct") val eligibleRemainingPct: Double? = null,
    @SerialName("policy_note") val policyNote: String? = null,
)

@Serializable
data class RemoteQuotaWindow(
    val id: String,
    val label: String,
    @SerialName("remaining_percent") val remainingPercent: Double? = null,
    @SerialName("used_percent") val usedPercent: Double? = null,
    @SerialName("window_seconds") val windowSeconds: ULong? = null,
    @SerialName("resets_at") val resetsAt: String? = null,
)

@Serializable
data class RemoteBankedReset(
    val id: String,
    val label: String,
    @SerialName("expires_at") val expiresAt: String? = null,
    @SerialName("effective_expires_at") val effectiveExpiresAt: String? = null,
    @SerialName("cutoff_by_subscription") val cutoffBySubscription: Boolean = false,
    @SerialName("survival_policy") val survivalPolicy: String? = null,
    @SerialName("usable_now") val usableNow: Boolean? = null,
    @SerialName("use_requires_limit") val useRequiresLimit: Boolean? = null,
)

@Serializable
data class RemoteDailyTokenBucket(
    val date: String,
    val tokens: ULong,
)

@Serializable
data class RemoteBurnPace(
    @SerialName("avg_daily_tokens") val avgDailyTokens: ULong = 0uL,
    @SerialName("required_daily_tokens") val requiredDailyTokens: ULong = 0uL,
    @SerialName("projected_waste_tokens") val projectedWasteTokens: ULong = 0uL,
    @SerialName("projected_days_to_empty") val projectedDaysToEmpty: Double? = null,
    val status: String = "on_track",
    @SerialName("daily_history") val dailyHistory: List<RemoteDailyTokenBucket> = emptyList(),
)

@Serializable
data class RemoteBurnPlan(
    @SerialName("deadline_at") val deadlineAt: String? = null,
    @SerialName("must_burn_usd") val mustBurnUsd: Double = 0.0,
    @SerialName("must_burn_tokens") val mustBurnTokens: ULong = 0uL,
    @SerialName("firm_usd") val firmUsd: Double = 0.0,
    @SerialName("conditional_usd") val conditionalUsd: Double = 0.0,
    @SerialName("banked_included") val bankedIncluded: Int = 0,
    @SerialName("pressure_usd_per_day") val pressureUsdPerDay: Double = 0.0,
)

@Serializable
data class RemoteTokenEstimate(
    @SerialName("tier_label") val tierLabel: String = "",
    @SerialName("effective_monthly_usd") val effectiveMonthlyUsd: Double = 0.0,
    @SerialName("weekly_capacity_tokens") val weeklyCapacityTokens: ULong = 0uL,
    @SerialName("remaining_weekly_tokens") val remainingWeeklyTokens: ULong? = null,
    @SerialName("banked_reset_tokens") val bankedResetTokens: ULong = 0uL,
    @SerialName("total_available_tokens") val totalAvailableTokens: ULong? = null,
    @SerialName("remaining_weekly_value_usd") val remainingWeeklyValueUsd: Double? = null,
    @SerialName("banked_reset_value_usd") val bankedResetValueUsd: Double = 0.0,
    @SerialName("total_available_value_usd") val totalAvailableValueUsd: Double? = null,
    @SerialName("daily_burn_target_usd") val dailyBurnTargetUsd: Double? = null,
    @SerialName("actual_7d_tokens") val actual7dTokens: ULong? = null,
    @SerialName("burn_pace") val burnPace: RemoteBurnPace? = null,
    @SerialName("burn_plan") val burnPlan: RemoteBurnPlan? = null,
)

@Serializable
data class RemoteAccountCard(
    val id: String,
    val provider: Provider,
    @SerialName("provider_name") val providerName: String,
    val label: String,
    val plan: String? = null,
    @SerialName("tier_label") val tierLabel: String,
    @SerialName("has_credentials") val hasCredentials: Boolean = false,
    @SerialName("is_active_local") val isActiveLocal: Boolean = false,
    val enabled: Boolean = true,
    @SerialName("burn_score") val burnScore: Double = 0.0,
    @SerialName("burn_reasons") val burnReasons: List<String> = emptyList(),
    @SerialName("auto_renew") val autoRenew: Boolean = true,
    @SerialName("monthly_cost") val monthlyCost: Double? = null,
    val currency: String? = null,
    @SerialName("next_renewal_iso") val nextRenewalIso: String? = null,
    @SerialName("renewal_days_left") val renewalDaysLeft: Long? = null,
    @SerialName("extra_credits_balance") val extraCreditsBalance: Double? = null,
    @SerialName("extra_credits_is_prepaid") val extraCreditsIsPrepaid: Boolean = false,
    @SerialName("manual_promo_credits_usd") val manualPromoCreditsUsd: Double? = null,
    @SerialName("manual_promo_credits_expires_at") val manualPromoCreditsExpiresAt: String? = null,
    val windows: List<RemoteQuotaWindow> = emptyList(),
    @SerialName("startable_window_ids") val startableWindowIds: List<String> = emptyList(),
    @SerialName("banked_resets") val bankedResets: List<RemoteBankedReset> = emptyList(),
    @SerialName("token_estimate") val tokenEstimate: RemoteTokenEstimate = RemoteTokenEstimate(),
    @SerialName("last_synced_at") val lastSyncedAt: String? = null,
    @SerialName("sync_failed") val syncFailed: Boolean = false,
    @SerialName("session_5h_mode") val session5hMode: String? = null,
    // Nullable so a missing field, an explicit `null`, and older Macs all decode cleanly.
    val perks: List<RemotePerk>? = null,
)

/** Read-only, identity-free subscription perk (no URLs, browser hints, or country). */
@Serializable
data class RemotePerk(
    val id: String = "",
    val title: String = "",
    val summary: String = "",
    val availability: String = "available",
    @SerialName("resets_monthly") val resetsMonthly: Boolean = false,
    @SerialName("requires_claim") val requiresClaim: Boolean = false,
    val claimed: Boolean = false,
    @SerialName("estimated_monthly_usd") val estimatedMonthlyUsd: Double? = null,
)

private val scopedWindowNames = listOf("spark", "fable", "sonnet", "opus", "oauth", "cowork", "overage_included")

fun isScopedSecondaryWindow(w: RemoteQuotaWindow): Boolean = scopedWindowNames.any {
    w.id.contains(it, ignoreCase = true) || w.label.contains(it, ignoreCase = true)
}

fun isPrimary5hWindow(w: RemoteQuotaWindow): Boolean {
    if (isScopedSecondaryWindow(w)) return false
    return w.id.equals("five_hour", ignoreCase = true) || (w.windowSeconds ?: 0uL) in 1uL..21600uL ||
        w.label.contains("5h", ignoreCase = true) || w.label.contains("session", ignoreCase = true)
}

fun isAggregateWeeklyWindow(w: RemoteQuotaWindow): Boolean {
    if (isScopedSecondaryWindow(w) || isPrimary5hWindow(w)) return false
    return w.id.equals("seven_day", ignoreCase = true) || (w.windowSeconds ?: 0uL) >= 86400uL ||
        w.label.contains("weekly", ignoreCase = true) || w.label.contains("7d", ignoreCase = true)
}

private val displaySecondaryTags = scopedWindowNames + listOf("haiku", "claude", "3p", "gpt-oss")
private val agyGroupRegex = Regex("^agy-(\\d+)-\\d+-", RegexOption.IGNORE_CASE)
private val codexAddRegex = Regex("^codex-add-(\\d+)-", RegexOption.IGNORE_CASE)
private val parenCadenceSuffixRegex = Regex("[\\s\\-_:/·]*\\((?:5h|7d|5[- ]hour|7[- ]day|session|weekly)\\)[\\s\\-_:/·]*$", RegexOption.IGNORE_CASE)
private val wordCadenceSuffixRegex = Regex("(^|[\\s\\-_:/·)])(?:five_hour|seven_day|5[-_ ]hour|7[-_ ]day|session|weekly|5h|7d)[\\s\\-_:/·]*$", RegexOption.IGNORE_CASE)
private val leadingIdCadenceRegex = Regex("^(?:five[_-]hour|seven[_-]day|session|weekly)[_-]+", RegexOption.IGNORE_CASE)
private val trimCadenceSeparators = charArrayOf(' ', '\t', '\n', '\r', '-', '_', ':', '/', '·')

private fun has5hShape(w: RemoteQuotaWindow): Boolean =
    w.id.equals("five_hour", ignoreCase = true) || (w.windowSeconds != null && w.windowSeconds <= 21600uL) ||
        w.label.contains("5h", ignoreCase = true) || w.label.contains("session", ignoreCase = true)

private fun hasWeeklyShape(w: RemoteQuotaWindow): Boolean =
    w.id.equals("seven_day", ignoreCase = true) || (w.windowSeconds != null && w.windowSeconds >= 86400uL) ||
        w.label.contains("weekly", ignoreCase = true) || w.label.contains("7d", ignoreCase = true)

private fun windowCadenceRank(w: RemoteQuotaWindow): Int {
    val secs = w.windowSeconds
    if (secs != null) return if (secs <= 21600uL) 0 else if (secs >= 86400uL) 2 else 1
    return if (has5hShape(w)) 0 else if (hasWeeklyShape(w)) 2 else 3
}

private fun stripTrailingCadence(raw: String): String {
    var cur = raw.trim(*trimCadenceSeparators)
    while (cur.isNotEmpty()) {
        val afterParen = parenCadenceSuffixRegex.replace(cur, "")
        val afterWord = wordCadenceSuffixRegex.replace(afterParen) { m ->
            if (m.groupValues[1] == ")") ")" else ""
        }
        val next = afterWord.trim(*trimCadenceSeparators)
        if (next == cur) break
        cur = next
    }
    return cur.lowercase()
}

/**
 * Orders quota windows canonically so primary 5h precedes primary 7d and scoped secondary
 * families keep their first-seen family order with 5h/session before 7d/weekly inside each family.
 */
fun orderQuotaWindows(windows: List<RemoteQuotaWindow>): List<RemoteQuotaWindow> {
    if (windows.size <= 1) return windows
    val families = HashMap<String, Int>()
    data class Key(val tier: Int, val fam: Int, val cadence: Int, val idx: Int)
    val keys = windows.mapIndexed { idx, w ->
        val cadence = windowCadenceRank(w)
        if (w.id.equals("claude-extra-usage", ignoreCase = true) || w.label.contains("extra usage", ignoreCase = true)) {
            return@mapIndexed Key(2, 0, cadence, idx)
        }
        val agyGroup = agyGroupRegex.find(w.id)?.groupValues?.get(1)?.toIntOrNull()
        val agySecondary = agyGroup != null && agyGroup > 0 &&
            !w.id.contains("gemini", ignoreCase = true) && !w.label.contains("gemini", ignoreCase = true)
        val isSecondary = displaySecondaryTags.any { w.id.contains(it, ignoreCase = true) || w.label.contains(it, ignoreCase = true) } ||
            w.id.startsWith("codex-add-", ignoreCase = true) || agySecondary
        if (!isSecondary && (isPrimary5hWindow(w) || isAggregateWeeklyWindow(w))) {
            return@mapIndexed Key(0, 0, cadence, idx)
        }
        val strippedLabel = stripTrailingCadence(w.label)
        val codexIdx = codexAddRegex.find(w.id)?.groupValues?.get(1)?.toIntOrNull()
        val famKey = when {
            agyGroup != null -> "agy:$agyGroup"
            codexIdx != null -> "codex-add:$codexIdx"
            strippedLabel.isNotEmpty() -> "lbl:$strippedLabel"
            else -> "id:${stripTrailingCadence(leadingIdCadenceRegex.replace(w.id, ""))}"
        }
        val fam = families.getOrPut(famKey) { families.size }
        Key(1, fam, cadence, idx)
    }
    return keys
        .sortedWith(compareBy<Key> { it.tier }.thenBy { it.fam }.thenBy { it.cadence }.thenBy { it.idx })
        .map { windows[it.idx] }
}

fun RemoteAccountCard.isWeeklyOnly(): Boolean {
    if (session5hMode != null) return session5hMode == "weekly_only"
    if (windows.any(::isPrimary5hWindow)) return false
    return when (provider) {
        Provider.Claude -> plan.orEmpty().contains("ultra", ignoreCase = true) || tierLabel.contains("ultra", ignoreCase = true)
        Provider.Codex -> windows.any(::isAggregateWeeklyWindow)
        Provider.Antigravity -> false
    }
}

fun RemoteBurnRecommendation.isWeeklyOnly(): Boolean {
    if (session5hMode != null) return session5hMode == "weekly_only"
    return sessionRemaining == null && tierLabel.contains("ultra", ignoreCase = true)
}

internal fun pct(value: Double?) = value?.takeIf { it.isFinite() }?.let { "${it.roundToInt()}%" } ?: "—"

fun formatRecommendationFallbackQuota(rec: RemoteBurnRecommendation, weeklyOnlyLabel: String): String {
    val weekly = "7d ${pct(rec.weeklyRemaining)}"
    return when {
        rec.isWeeklyOnly() -> "$weeklyOnlyLabel · $weekly"
        rec.sessionRemaining == null -> weekly
        else -> "5h ${pct(rec.sessionRemaining)} · $weekly"
    }
}

@Serializable
data class RemoteTimelineEvent(
    val id: String,
    val kind: String,
    val at: String,
    @SerialName("nominal_at") val nominalAt: String? = null,
    @SerialName("days_from_now") val daysFromNow: Double = 0.0,
    val provider: Provider? = null,
    @SerialName("account_id") val accountId: String? = null,
    @SerialName("account_label") val accountLabel: String = "",
    val title: String,
    val detail: String = "",
    val urgent: Boolean = false,
    @SerialName("value_usd") val valueUsd: Double? = null,
    val tokens: ULong? = null,
    @SerialName("remaining_percent") val remainingPercent: Double? = null,
    @SerialName("policy_tag") val policyTag: String? = null,
    @SerialName("policy_note") val policyNote: String? = null,
)

@Serializable
data class RemoteChartBucket(
    val key: String,
    val label: String,
    val tokens: ULong = 0uL,
    @SerialName("api_usd") val apiUsd: Double = 0.0,
    val granularity: String = "day",
)

@Serializable
data class RemoteAccountEfficiency(
    @SerialName("account_id") val accountId: String,
    val label: String,
    val provider: Provider,
    @SerialName("provider_name") val providerName: String,
    @SerialName("tier_label") val tierLabel: String,
    @SerialName("monthly_subscription_usd") val monthlySubscriptionUsd: Double = 0.0,
    @SerialName("period_subscription_usd") val periodSubscriptionUsd: Double = 0.0,
    @SerialName("utilization_pct") val utilizationPct: Double? = null,
    @SerialName("utilized_usd") val utilizedUsd: Double = 0.0,
    @SerialName("idle_usd") val idleUsd: Double = 0.0,
    val status: String = "measuring",
    @SerialName("tracked_days") val trackedDays: Int = 0,
    @SerialName("active_days") val activeDays: Int = 0,
    @SerialName("full_burn_weeks") val fullBurnWeeks: Int = 0,
    @SerialName("is_estimated") val isEstimated: Boolean = false,
)

@Serializable
data class RemoteProviderSpend(
    val provider: Provider,
    @SerialName("provider_name") val providerName: String,
    val tokens: ULong = 0uL,
    @SerialName("local_tokens") val localTokens: ULong = 0uL,
    @SerialName("api_usd") val apiUsd: Double = 0.0,
    @SerialName("monthly_subscription_usd") val monthlySubscriptionUsd: Double = 0.0,
    @SerialName("period_subscription_usd") val periodSubscriptionUsd: Double = 0.0,
    @SerialName("utilization_pct") val utilizationPct: Double? = null,
    @SerialName("utilized_usd") val utilizedUsd: Double = 0.0,
    @SerialName("idle_usd") val idleUsd: Double = 0.0,
    @SerialName("active_days") val activeDays: Int = 0,
    val status: String = "measuring",
    @SerialName("roi_multiplier") val roiMultiplier: Double? = null,
    val sessions: Int = 0,
    @SerialName("fast_tokens") val fastTokens: ULong = 0uL,
)

@Serializable
data class RemoteModelSpend(
    val model: String,
    val provider: Provider,
    @SerialName("speed_tier") val speedTier: String? = null,
    val tokens: ULong = 0uL,
    @SerialName("api_usd") val apiUsd: Double = 0.0,
)

@Serializable
data class RemoteProjectSpend(
    val project: String,
    val provider: Provider,
    val tokens: ULong = 0uL,
    @SerialName("api_usd") val apiUsd: Double = 0.0,
    val sessions: Int = 0,
)

@Serializable
data class RemoteUsageAnalytics(
    val range: String = "30d",
    @SerialName("billed_months") val billedMonths: Double = 1.0,
    @SerialName("monthly_subscription_usd") val monthlySubscriptionUsd: Double = 0.0,
    @SerialName("period_subscription_usd") val periodSubscriptionUsd: Double = 0.0,
    @SerialName("overall_utilization_pct") val overallUtilizationPct: Double? = null,
    @SerialName("total_utilized_usd") val totalUtilizedUsd: Double? = null,
    @SerialName("total_idle_usd") val totalIdleUsd: Double? = null,
    @SerialName("api_equivalent_usd_30d") val apiEquivalentUsd30d: Double = 0.0,
    @SerialName("roi_multiplier") val roiMultiplier: Double? = null,
    @SerialName("total_tokens_30d") val totalTokens30d: ULong = 0uL,
    @SerialName("total_sessions_30d") val totalSessions30d: Int = 0,
    @SerialName("archive_since") val archiveSince: String? = null,
    @SerialName("archive_days") val archiveDays: Int? = null,
    @SerialName("chart_buckets") val chartBuckets: List<RemoteChartBucket> = emptyList(),
    @SerialName("by_account") val byAccount: List<RemoteAccountEfficiency> = emptyList(),
    @SerialName("by_provider") val byProvider: List<RemoteProviderSpend> = emptyList(),
    @SerialName("top_models") val topModels: List<RemoteModelSpend> = emptyList(),
    @SerialName("top_projects") val topProjects: List<RemoteProjectSpend> = emptyList(),
)

@Serializable
data class RemoteAutoRedeemStatus(
    @SerialName("armed_count") val armedCount: Int = 0,
    @SerialName("keep_awake_active") val keepAwakeActive: Boolean = false,
    @SerialName("next_credit_label") val nextCreditLabel: String? = null,
    @SerialName("next_account_label") val nextAccountLabel: String? = null,
    @SerialName("next_provider") val nextProvider: Provider? = null,
    @SerialName("next_expires_at") val nextExpiresAt: String? = null,
    @SerialName("next_trigger_at") val nextTriggerAt: String? = null,
    @SerialName("next_usable_now") val nextUsableNow: Boolean = false,
    @SerialName("next_has_usage") val nextHasUsage: Boolean = false,
    @SerialName("next_skip_reason") val nextSkipReason: String? = null,
    @SerialName("last_attempt_at") val lastAttemptAt: String? = null,
    @SerialName("last_attempt_outcome") val lastAttemptOutcome: String? = null,
    @SerialName("last_attempt_error") val lastAttemptError: String? = null,
    @SerialName("last_attempt_provider") val lastAttemptProvider: Provider? = null,
    @SerialName("last_attempt_account_label") val lastAttemptAccountLabel: String? = null,
    @SerialName("last_attempt_credit_label") val lastAttemptCreditLabel: String? = null,
    @SerialName("last_attempt_detail") val lastAttemptDetail: String? = null,
)

@Serializable
data class RemoteProtectedCapacity(
    val provider: String = "",
    @SerialName("protected_pct") val protectedPct: Double = 0.0,
    @SerialName("protected_until") val protectedUntil: String? = null,
    val note: String? = null,
)

@Serializable
data class RemoteQuotas(
    @SerialName("generated_at") val generatedAt: String,
    val range: String = "30d",
    @SerialName("notifications_enabled") val notificationsEnabled: Boolean = true,
    @SerialName("auto_start_5h_enabled") val autoStart5hEnabled: Boolean = true,
    @SerialName("monthly_utilization_pct") val monthlyUtilizationPct: Double? = null,
    @SerialName("monthly_utilized_usd") val monthlyUtilizedUsd: Double? = null,
    val summary: RemoteDashboardSummary = RemoteDashboardSummary(),
    val recommendations: List<RemoteBurnRecommendation> = emptyList(),
    val accounts: List<RemoteAccountCard> = emptyList(),
    val timeline: List<RemoteTimelineEvent> = emptyList(),
    val analytics: RemoteUsageAnalytics? = null,
    @SerialName("auto_redeem_status") val autoRedeemStatus: RemoteAutoRedeemStatus? = null,
    @SerialName("protected_capacity") val protectedCapacity: List<RemoteProtectedCapacity> = emptyList(),
)
