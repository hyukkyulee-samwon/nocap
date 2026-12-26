package com.nocap.mobile.core

import java.util.Locale
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

/**
 * Identity-safe path projection rules for remote mobile clients.
 * Raw Mac filesystem paths (e.g. `/Users/alice/work/nocap`) are strictly projected
 * down to the final project/worktree folder basename so PII never leaks onto mobile UI.
 */
object BotPathRules {
    fun projectFolderName(raw: String?): String? {
        if (raw == null) return null
        val trimmed = raw.trim().trimEnd('/', '\\')
        if (trimmed.isEmpty()) return null
        val last = trimmed.substringAfterLast('/').substringAfterLast('\\').trim()
        if (last.isEmpty() || last == "." || last == ".." || last == "~") return null
        if (last.length == 2 && last[1] == ':' && last[0].isLetter()) return null
        return last
    }
}

enum class BotScopeMode {
    /** `!allowWrite && !allowApprovals` — read-only inspection & dry-run simulation only. */
    ViewOnly,
    /** `allowWrite && !allowApprovals` — can trigger/toggle ReadOnly bots; cannot run/enable WorktreeWrite bots or resolve Needs You items. */
    WriteOnly,
    /** `!allowWrite && allowApprovals` — can resolve Needs You items; cannot trigger/toggle bots. */
    ApprovalsOnly,
    /** `allowWrite && allowApprovals` — full bot & Needs You control while online. */
    FullAccess,
}

/**
 * Strict 3-way paired-device permission matrix enforced in both Compose UI and `BotsController`.
 *
 * - `View only` (`!allowWrite && !allowApprovals`): `canTriggerRun == false`, `canToggleBot == false`,
 *   `canRespondNeedsYou == false`; read-only list, run logs, and dry-run simulation remain available when `online`.
 * - `Write` (`allowWrite`): enables `canTriggerRun(bot)` and `canToggleBot(bot)` on `ReadOnly` bots when `online`;
 *   `WorktreeWrite` bots additionally require `allowApprovals`.
 * - `Approvals` (`allowApprovals`): enables `canRespondNeedsYou` (and unlocks `WorktreeWrite` bots when paired with `allowWrite`) when `online`.
 */
data class BotPermissions(
    val online: Boolean,
    val allowWrite: Boolean,
    val allowApprovals: Boolean,
) {
    val scopeMode: BotScopeMode
        get() = when {
            allowWrite && allowApprovals -> BotScopeMode.FullAccess
            allowWrite -> BotScopeMode.WriteOnly
            allowApprovals -> BotScopeMode.ApprovalsOnly
            else -> BotScopeMode.ViewOnly
        }

    val isViewOnly: Boolean get() = !allowWrite && !allowApprovals
    val canFetchBots: Boolean get() = online
    val canFetchRuns: Boolean get() = online
    val canDryRun: Boolean get() = online
    val canTriggerRun: Boolean get() = online && allowWrite
    val canToggleBot: Boolean get() = online && allowWrite
    val canRespondNeedsYou: Boolean get() = online && allowApprovals

    fun canTriggerRun(bot: RemoteBotSummary): Boolean =
        canTriggerRun && (!bot.isWorktreeWrite || allowApprovals)

    fun canToggleBot(bot: RemoteBotSummary): Boolean =
        canToggleBot && (!bot.isWorktreeWrite || allowApprovals)
}

enum class BotStatusKind {
    Idle,
    Running,
    Paused,
    BlockedByGate,
    NeedsYou,
    Error;

    companion object {
        fun fromWire(raw: String?, enabled: Boolean = true): BotStatusKind = when (raw?.trim()?.lowercase(Locale.ROOT)) {
            "running" -> Running
            "paused" -> Paused
            "blocked_by_gate" -> BlockedByGate
            "needs_you" -> NeedsYou
            "error" -> Error
            "idle" -> if (enabled) Idle else Paused
            else -> if (enabled) Idle else Paused
        }
    }
}

enum class BotPermissionKind {
    ReadOnly,
    WorktreeWrite;

    companion object {
        fun fromWire(raw: String?): BotPermissionKind = when (raw?.trim()?.lowercase(Locale.ROOT)) {
            "worktree_write" -> WorktreeWrite
            else -> ReadOnly
        }
    }
}

enum class BotRunOutcomeKind {
    Success,
    NeedsYou,
    SkippedByGate,
    Failed,
    TimedOut,
    Cancelled;

    companion object {
        fun fromWire(raw: String?): BotRunOutcomeKind? = when (raw?.trim()?.lowercase(Locale.ROOT)) {
            "success" -> Success
            "needs_you" -> NeedsYou
            "skipped_by_gate" -> SkippedByGate
            "failed" -> Failed
            "timed_out" -> TimedOut
            "cancelled" -> Cancelled
            else -> null
        }
    }
}

enum class BotRunTriggerKind {
    Scheduled,
    CatchUp,
    Manual,
    DryRun;

    companion object {
        fun fromWire(raw: String?): BotRunTriggerKind = when (raw?.trim()?.lowercase(Locale.ROOT)) {
            "scheduled" -> Scheduled
            "catch_up" -> CatchUp
            "dry_run" -> DryRun
            else -> Manual
        }
    }
}

enum class NeedsYouStatusKind {
    Pending,
    Resolved,
    Dismissed,
    Expired;

    companion object {
        fun fromWire(raw: String?): NeedsYouStatusKind = when (raw?.trim()?.lowercase(Locale.ROOT)) {
            "resolved" -> Resolved
            "dismissed" -> Dismissed
            "expired" -> Expired
            else -> Pending
        }
    }
}

enum class GateDenyReasonKind(val wireCode: String) {
    QuotaDepletedOrBankedTrap("quota_depleted_or_banked_trap"),
    BelowProtectedCapacity("below_protected_capacity"),
    StaleQuota("stale_quota"),
    UnknownQuota("unknown_quota"),
    Session5hHeadroomLow("session_5h_headroom_low"),
    TriggerConditionUnmet("trigger_condition_unmet"),
    OutsideActiveHours("outside_active_hours"),
    DailyRunCapReached("daily_run_cap_reached"),
    DailySpendCapReached("daily_spend_cap_reached"),
    AlreadyRunning("already_running"),
    InBackoff("in_backoff"),
    BotDisabled("bot_disabled"),
    NoMatchingAccounts("no_matching_accounts");

    companion object {
        fun fromWire(raw: String?): GateDenyReasonKind? {
            val clean = raw?.trim()?.lowercase(Locale.ROOT)?.takeIf { it.isNotEmpty() } ?: return null
            if (clean == "session5h_headroom_low") return Session5hHeadroomLow
            return entries.firstOrNull { it.wireCode == clean }
        }
    }
}

@Serializable
data class RemoteBotSummary(
    val id: String,
    val name: String,
    val description: String? = null,
    @SerialName("template_id") val templateId: String? = null,
    val enabled: Boolean = true,
    val status: String = "idle",
    val provider: Provider? = null,
    @SerialName("account_id") val accountId: String? = null,
    @SerialName("account_label") val accountLabel: String? = null,
    val model: String? = null,
    @SerialName("project") private val wireProject: String? = null,
    @SerialName("cwd") private val wireCwd: String? = null,
    @SerialName("permission_mode") val permissionMode: String = "read_only",
    @SerialName("schedule_summary") val scheduleSummary: String? = null,
    @SerialName("schedule_kind") val scheduleKind: String? = null,
    @SerialName("cron_expr") val cronExpr: String? = null,
    @SerialName("interval_mins") val intervalMins: Int? = null,
    val timezone: String = "local",
    @SerialName("active_hours_start") val activeHoursStart: Int? = null,
    @SerialName("active_hours_end") val activeHoursEnd: Int? = null,
    @SerialName("min_surplus_pct") val minSurplusPct: Double = 15.0,
    @SerialName("safety_margin_pct") val safetyMarginPct: Double = 10.0,
    @SerialName("max_runs_per_day") val maxRunsPerDay: Int = 6,
    @SerialName("next_run_at") val nextRunAt: String? = null,
    @SerialName("last_run_at") val lastRunAt: String? = null,
    @SerialName("last_outcome") val lastOutcome: String? = null,
    @SerialName("runs_today") val runsToday: Int = 0,
    @SerialName("spend_today_usd") val spendTodayUsd: Double = 0.0,
    @SerialName("consecutive_failures") val consecutiveFailures: Int = 0,
    @SerialName("backoff_until") val backoffUntil: String? = null,
    @SerialName("pending_needs_you_count") val pendingNeedsYouCount: Int = 0,
    @SerialName("last_gate_denial") val lastGateDenial: String? = null,
) {
    /** Identity-safe project folder basename only (never exposes raw Mac home paths). */
    val project: String
        get() = BotPathRules.projectFolderName(wireProject)
            ?: BotPathRules.projectFolderName(wireCwd)
            ?: ""

    val statusKind: BotStatusKind get() = BotStatusKind.fromWire(status, enabled)
    val permissionKind: BotPermissionKind get() = BotPermissionKind.fromWire(permissionMode)
    val isWorktreeWrite: Boolean get() = permissionKind == BotPermissionKind.WorktreeWrite
    val lastOutcomeKind: BotRunOutcomeKind? get() = BotRunOutcomeKind.fromWire(lastOutcome)
    val lastGateDenialKind: GateDenyReasonKind? get() = GateDenyReasonKind.fromWire(lastGateDenial)

    /** Returns an identity-safe copy with raw `cwd` dropped and `project` reduced to basename. */
    fun sanitized(): RemoteBotSummary = copy(
        wireProject = project.ifEmpty { null },
        wireCwd = null,
    )
}

@Serializable
data class RemoteGateCandidateEval(
    @SerialName("account_id") val accountId: String,
    val label: String,
    val provider: Provider,
    @SerialName("remaining_pct") val remainingPct: Double? = null,
    @SerialName("protected_pct") val protectedPct: Double = 0.0,
    @SerialName("safety_margin_pct") val safetyMarginPct: Double = 10.0,
    @SerialName("surplus_pct") val surplusPct: Double? = null,
    @SerialName("session_5h_remaining_pct") val session5hRemainingPct: Double? = null,
    @SerialName("quota_age_secs") val quotaAgeSecs: Long? = null,
    val admitted: Boolean = false,
    @SerialName("deny_reason") val denyReason: String? = null,
    val detail: String = "",
) {
    val denyReasonKind: GateDenyReasonKind? get() = GateDenyReasonKind.fromWire(denyReason)
    val effectiveFloorPct: Double get() = (protectedPct + safetyMarginPct).coerceIn(0.0, 100.0)
}

@Serializable
data class RemoteBotDryRunReport(
    val admitted: Boolean,
    @SerialName("deny_reason") val denyReason: String? = null,
    @SerialName("selected_account_id") val selectedAccountId: String? = null,
    @SerialName("selected_account_label") val selectedAccountLabel: String? = null,
    @SerialName("selected_provider") val selectedProvider: Provider? = null,
    @SerialName("next_scheduled_runs") val nextScheduledRuns: List<String> = emptyList(),
    val candidates: List<RemoteGateCandidateEval> = emptyList(),
    @SerialName("evaluated_at") val evaluatedAt: String = "",
) {
    val denyReasonKind: GateDenyReasonKind? get() = GateDenyReasonKind.fromWire(denyReason)

    val resolvedSelectedAccountLabel: String?
        get() = selectedAccountLabel?.takeIf { it.isNotBlank() }
            ?: selectedAccountId?.let { id -> candidates.firstOrNull { it.accountId == id }?.label }
}

@Serializable
data class RemoteBotRunSummary(
    val id: String,
    @SerialName("bot_id") val botId: String,
    @SerialName("bot_name") val botName: String = "",
    val trigger: String = "manual",
    val outcome: String = "success",
    val provider: Provider? = null,
    @SerialName("account_id") val accountId: String? = null,
    @SerialName("account_label") val accountLabel: String? = null,
    val model: String? = null,
    @SerialName("started_at") val startedAt: String,
    @SerialName("finished_at") val finishedAt: String? = null,
    @SerialName("duration_ms") val durationMs: Long? = null,
    @SerialName("exit_code") val exitCode: Int? = null,
    val summary: String = "",
    @SerialName("output_redacted") val outputRedacted: String = "",
    @SerialName("diff_redacted") val diffRedacted: String? = null,
    @SerialName("worktree_branch") val worktreeBranch: String? = null,
    @SerialName("worktree_folder") private val wireWorktreeFolder: String? = null,
    @SerialName("worktree_path") private val wireWorktreePath: String? = null,
    @SerialName("redactions_applied") val redactionsApplied: Int = 0,
    @SerialName("est_cost_usd") val estCostUsd: Double? = null,
    @SerialName("needs_you_id") val needsYouId: String? = null,
) {
    val worktreeFolder: String?
        get() = BotPathRules.projectFolderName(wireWorktreeFolder)
            ?: BotPathRules.projectFolderName(wireWorktreePath)

    val outcomeKind: BotRunOutcomeKind? get() = BotRunOutcomeKind.fromWire(outcome)
    val triggerKind: BotRunTriggerKind get() = BotRunTriggerKind.fromWire(trigger)

    fun sanitized(): RemoteBotRunSummary = copy(
        wireWorktreeFolder = worktreeFolder,
        wireWorktreePath = null,
    )
}

@Serializable
data class RemoteNeedsYouAction(
    val id: String,
    @SerialName("label_en") val labelEn: String = "",
    @SerialName("label_ko") val labelKo: String = "",
    val label: String = "",
    val style: String = "secondary",
) {
    fun localizedLabel(korean: Boolean): String {
        val preferred = if (korean) labelKo else labelEn
        val fallback = if (korean) labelEn else labelKo
        return preferred.ifBlank { fallback.ifBlank { label.ifBlank { id } } }
    }

    val isPrimary: Boolean get() = style.equals("primary", ignoreCase = true)
    val isDanger: Boolean get() = style.equals("danger", ignoreCase = true)
}

@Serializable
data class RemoteNeedsYouItem(
    val id: String,
    @SerialName("bot_id") val botId: String,
    @SerialName("bot_name") val botName: String = "",
    @SerialName("run_id") val runId: String = "",
    val provider: Provider,
    val status: String = "pending",
    val title: String,
    val summary: String = "",
    @SerialName("diff_preview") val diffPreview: String? = null,
    @SerialName("worktree_branch") val worktreeBranch: String? = null,
    @SerialName("project") private val wireProject: String? = null,
    @SerialName("cwd") private val wireCwd: String? = null,
    @SerialName("suggested_actions") val suggestedActions: List<RemoteNeedsYouAction> = emptyList(),
    @SerialName("created_at") val createdAt: String,
    @SerialName("expires_at") val expiresAt: String? = null,
    @SerialName("resolved_at") val resolvedAt: String? = null,
    @SerialName("resolved_action") val resolvedAction: String? = null,
    val note: String? = null,
) {
    val project: String?
        get() = BotPathRules.projectFolderName(wireProject)
            ?: BotPathRules.projectFolderName(wireCwd)

    val statusKind: NeedsYouStatusKind get() = NeedsYouStatusKind.fromWire(status)
    val isPending: Boolean get() = statusKind == NeedsYouStatusKind.Pending

    fun needsConfirmation(actionId: String): Boolean = when (actionId) {
        "merge_worktree" -> true
        "discard_worktree", "dismiss" -> !worktreeBranch.isNullOrBlank()
        else -> false
    }

    fun sanitized(): RemoteNeedsYouItem = copy(
        wireProject = project,
        wireCwd = null,
    )
}

@Serializable
data class RemoteBotsSnapshot(
    val bots: List<RemoteBotSummary> = emptyList(),
    @SerialName("needs_you") val needsYou: List<RemoteNeedsYouItem> = emptyList(),
    @SerialName("active_run_count") val activeRunCount: Int = 0,
    @SerialName("pending_needs_you_count") val pendingNeedsYouCount: Int = 0,
    @SerialName("generated_at") val generatedAt: String? = null,
) {
    val pendingItems: List<RemoteNeedsYouItem>
        get() = needsYou.filter { it.isPending }

    val effectivePendingNeedsYouCount: Int
        get() = maxOf(pendingNeedsYouCount, pendingItems.size)

    val effectiveActiveRunCount: Int
        get() = maxOf(activeRunCount, bots.count { it.statusKind == BotStatusKind.Running })

    fun sanitized(): RemoteBotsSnapshot = copy(
        bots = bots.map(RemoteBotSummary::sanitized),
        needsYou = needsYou.map(RemoteNeedsYouItem::sanitized),
    )
}

@Serializable
data class RemoteBotsReply(
    val ok: Boolean = false,
    val error: String? = null,
    val snapshot: RemoteBotsSnapshot? = null,
)

@Serializable
data class RemoteBotRunsReply(
    val ok: Boolean = false,
    val error: String? = null,
    @SerialName("bot_id") val botId: String? = null,
    val runs: List<RemoteBotRunSummary> = emptyList(),
)

@Serializable
data class RemoteBotDryRunReply(
    val ok: Boolean = false,
    val error: String? = null,
    @SerialName("dry_run") val dryRun: RemoteBotDryRunReport? = null,
)

@Serializable
data class RemoteBotTriggerReply(
    val ok: Boolean = false,
    val started: Boolean = false,
    val error: String? = null,
    @SerialName("run_id") val runId: String? = null,
    @SerialName("deny_reason") val denyReason: String? = null,
    @SerialName("dry_run") val dryRun: RemoteBotDryRunReport? = null,
    val bot: RemoteBotSummary? = null,
)

@Serializable
data class RemoteBotToggleReply(
    val ok: Boolean = false,
    val enabled: Boolean? = null,
    val error: String? = null,
    val bot: RemoteBotSummary? = null,
)

@Serializable
data class RemoteNeedsYouRespondReply(
    val ok: Boolean = false,
    val error: String? = null,
    val message: String? = null,
    val item: RemoteNeedsYouItem? = null,
)
