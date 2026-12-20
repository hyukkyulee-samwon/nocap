package com.nocap.mobile.core

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement

val WireJson = Json {
    ignoreUnknownKeys = true
    classDiscriminator = "provider"
}

@Serializable
enum class Provider(val label: String) {
    @SerialName("codex") Codex("Codex"),
    @SerialName("claude") Claude("Claude Code"),
    @SerialName("antigravity") Antigravity("Antigravity"),
}

@Serializable
sealed interface ProviderSettings {
    val model: String?
    val effort: String?

    @Serializable @SerialName("codex")
    data class Codex(
        override val model: String? = null,
        override val effort: String? = null,
        @SerialName("service_tier") val serviceTier: String? = null,
        @SerialName("approval_policy") val approvalPolicy: String? = null,
        @SerialName("sandbox_mode") val sandboxMode: String? = null,
    ) : ProviderSettings

    @Serializable @SerialName("claude")
    data class Claude(
        override val model: String? = null,
        override val effort: String? = null,
        @SerialName("permission_mode") val permissionMode: String? = null,
        @SerialName("allowed_tools") val allowedTools: List<String> = emptyList(),
    ) : ProviderSettings

    @Serializable @SerialName("antigravity")
    data class Antigravity(
        override val model: String? = null,
        override val effort: String? = null,
        val mode: String? = null,
    ) : ProviderSettings
}

fun Provider.defaultSettings(): ProviderSettings = when (this) {
    Provider.Codex -> ProviderSettings.Codex(approvalPolicy = "never", sandboxMode = "danger-full-access")
    Provider.Claude -> ProviderSettings.Claude(permissionMode = "auto")
    Provider.Antigravity -> ProviderSettings.Antigravity(mode = "auto")
}

@Serializable
data class ServiceTierOption(
    val id: String,
    val name: String,
    val description: String? = null,
)

@Serializable
data class ModelOption(
    val id: String,
    @SerialName("display_name") val displayName: String,
    val description: String? = null,
    @SerialName("default_effort") val defaultEffort: String? = null,
    @SerialName("supported_efforts") val supportedEfforts: List<String> = emptyList(),
    @SerialName("service_tiers") val serviceTiers: List<ServiceTierOption> = emptyList(),
    @SerialName("is_default") val isDefault: Boolean = false,
)

@Serializable
data class SlashCommandInfo(
    val name: String,
    val description: String = "",
    val source: String = "builtin",
    val trigger: String = "/",
    @SerialName("argument_hint") val argumentHint: String? = null,
    val aliases: List<String> = emptyList(),
    val execution: String? = null,
)

@Serializable
data class ProviderCapabilities(
    val provider: Provider,
    val available: Boolean,
    val surface: String,
    @SerialName("cli_version") val cliVersion: String? = null,
    @SerialName("unavailable_reason") val unavailableReason: String? = null,
    @SerialName("install_hint") val installHint: String? = null,
    @SerialName("supports_streaming") val supportsStreaming: Boolean,
    @SerialName("supports_steer") val supportsSteer: Boolean,
    @SerialName("supports_interrupt") val supportsInterrupt: Boolean,
    @SerialName("supports_approvals") val supportsApprovals: Boolean,
    @SerialName("supports_live_settings") val supportsLiveSettings: Boolean,
    val models: List<ModelOption> = emptyList(),
    @SerialName("permission_modes") val permissionModes: List<String> = emptyList(),
    @SerialName("approval_policies") val approvalPolicies: List<String> = emptyList(),
    @SerialName("sandbox_modes") val sandboxModes: List<String> = emptyList(),
    @SerialName("slash_commands") val slashCommands: List<String> = emptyList(),
    @SerialName("slash_command_entries") val slashCommandEntries: List<SlashCommandInfo> = emptyList(),
    @SerialName("observed_at") val observedAt: String,
)

internal val KNOWN_INTERRUPTED_REASONS = setOf("interrupted_by_restart", "transport_closed")
private val ACTIVE_THREAD_STATUSES = setOf("in_progress", "inprogress", "running", "active", "stopping")

const val DEFAULT_SUGGESTED_RESUME_PROMPT =
    "Previous turn was interrupted. Inspect current workspace/git state first, keep valid edits, and continue from where we stopped."

@Serializable
data class HarnessThreadSummary(
    @SerialName("thread_id") val threadId: String,
    @SerialName("native_resume_id") val nativeResumeId: String? = null,
    val provider: Provider,
    val title: String,
    val cwd: String? = null,
    val status: String,
    @SerialName("active_turn_id") val activeTurnId: String? = null,
    val settings: ProviderSettings,
    @SerialName("pending_approval_count") val pendingApprovalCount: ULong = 0uL,
    val epoch: String,
    @SerialName("last_seq") val lastSeq: ULong,
    @SerialName("last_completed_seq") val lastCompletedSeq: ULong? = null,
    @SerialName("updated_at") val updatedAt: String,
    val model: String? = null,
    @SerialName("last_error") val lastError: String? = null,
    @SerialName("remote_shared") val remoteShared: Boolean = false,
    @SerialName("parent_thread_id") val parentThreadId: String? = null,
    @SerialName("interrupted_reason") val interruptedReason: String? = null,
) {
    /**
     * Non-null when the thread's last turn was interrupted (by restart or transport close)
     * and no active turn is currently running. Falls back to [lastError] on older snapshots.
     */
    val effectiveInterruptedReason: String?
        get() {
            if (activeTurnId != null || status.lowercase() in ACTIVE_THREAD_STATUSES) return null
            val explicit = interruptedReason?.trim()?.takeIf { it.isNotEmpty() }
            if (explicit != null) return explicit
            val code = lastError?.trim()?.substringBefore(':')?.trim()
            return code?.takeIf { it in KNOWN_INTERRUPTED_REASONS }
        }

    val isInterrupted: Boolean
        get() = effectiveInterruptedReason != null
}

@Serializable
data class ThreadRecoveryWorkspace(
    @SerialName("git_branch") val gitBranch: String? = null,
    @SerialName("git_revision") val gitRevision: String? = null,
    @SerialName("git_status_short") val gitStatusShort: List<String> = emptyList(),
    @SerialName("git_diff_stat") val gitDiffStat: String? = null,
    @SerialName("dirty_files") val dirtyFiles: Int = 0,
)

@Serializable
data class ThreadRecoveryContext(
    @SerialName("thread_id") val threadId: String,
    val provider: Provider,
    val reason: String = "interrupted_by_restart",
    @SerialName("interrupted_at") val interruptedAt: String = "",
    @SerialName("last_prompt_preview") val lastPromptPreview: String? = null,
    @SerialName("last_turn_id") val lastTurnId: String? = null,
    @SerialName("native_resume_id") val nativeResumeId: String? = null,
    val cwd: String? = null,
    val workspace: ThreadRecoveryWorkspace? = null,
    @SerialName("suggested_resume_prompt") val suggestedResumePrompt: String = DEFAULT_SUGGESTED_RESUME_PROMPT,
    @SerialName("stale_approvals_cleared") val staleApprovalsCleared: Boolean = false,
    @SerialName("can_resume_native") val canResumeNative: Boolean = false,
)

@Serializable
data class ThreadRecoverReq(
    val prompt: String? = null,
    @SerialName("command_id") val commandId: String,
)

@Serializable
data class ThreadRecoverReply(
    val ok: Boolean = false,
    @SerialName("thread_id") val threadId: String = "",
    @SerialName("turn_id") val turnId: String? = null,
    val message: String? = null,
    val error: String? = null,
)

@Serializable
data class ThreadRecoveryState(
    @SerialName("thread_id") val threadId: String,
    val provider: Provider,
    @SerialName("fallback_reason") val fallbackReason: String? = null,
    val context: ThreadRecoveryContext? = null,
    val loading: Boolean = false,
    val resuming: Boolean = false,
    val dismissing: Boolean = false,
    val dismissed: Boolean = false,
    @SerialName("dismissed_marker") val dismissedMarker: String? = null,
    @SerialName("loaded_marker") val loadedMarker: String? = null,
    @SerialName("last_command_id") val lastCommandId: String? = null,
    val error: String? = null,
    @SerialName("allow_write") val allowWrite: Boolean = true,
    val offline: Boolean = false,
    val privacy: Boolean = false,
) {
    val effectiveReason: String
        get() = context?.reason?.takeIf { it.isNotBlank() }
            ?: fallbackReason?.takeIf { it.isNotBlank() }
            ?: "interrupted_by_restart"

    val suggestedPrompt: String
        get() = context?.suggestedResumePrompt?.takeIf { it.isNotBlank() }
            ?: DEFAULT_SUGGESTED_RESUME_PROMPT
}

@Serializable
data class RemoteRelaySection(
    val id: String,
    val title: String,
    val kind: String,
    val content: String,
    val included: Boolean,
    @SerialName("redacted_count") val redactedCount: Int = 0,
)

@Serializable
data class RemoteRelayPreviewReq(
    @SerialName("source_thread_id") val sourceThreadId: String? = null,
    @SerialName("source_provider") val sourceProvider: Provider? = null,
    @SerialName("source_session_id") val sourceSessionId: String? = null,
    @SerialName("target_provider") val targetProvider: Provider? = null,
)

@Serializable
data class RemoteRelayPreview(
    @SerialName("source_provider") val sourceProvider: Provider,
    @SerialName("source_label") val sourceLabel: String,
    @SerialName("source_thread_id") val sourceThreadId: String? = null,
    @SerialName("source_session_id") val sourceSessionId: String? = null,
    val cwd: String? = null,
    @SerialName("git_branch") val gitBranch: String? = null,
    @SerialName("git_revision") val gitRevision: String? = null,
    @SerialName("changed_files") val changedFiles: List<String> = emptyList(),
    @SerialName("recommended_target") val recommendedTarget: Provider,
    @SerialName("target_candidates") val targetCandidates: List<Provider> = emptyList(),
    val reason: String,
    val sections: List<RemoteRelaySection> = emptyList(),
    @SerialName("suggested_prompt") val suggestedPrompt: String,
    @SerialName("total_redactions") val totalRedactions: Int = 0,
    @SerialName("preserve_remote_shared") val preserveRemoteShared: Boolean = false,
    @SerialName("preview_id") val previewId: String? = null,
)

@Serializable
data class RemoteRelayExecuteReq(
    @SerialName("source_thread_id") val sourceThreadId: String? = null,
    @SerialName("source_provider") val sourceProvider: Provider? = null,
    @SerialName("source_session_id") val sourceSessionId: String? = null,
    @SerialName("target_provider") val targetProvider: Provider,
    val cwd: String? = null,
    @SerialName("included_section_ids") val includedSectionIds: List<String> = emptyList(),
    @SerialName("custom_prompt") val customPrompt: String? = null,
    @SerialName("create_worktree") val createWorktree: Boolean = false,
    @SerialName("preserve_remote_shared") val preserveRemoteShared: Boolean? = null,
    @SerialName("preview_id") val previewId: String? = null,
)

@Serializable
data class RemoteRelayExecuteReply(
    val ok: Boolean,
    @SerialName("thread_id") val threadId: String? = null,
    @SerialName("target_provider") val targetProvider: Provider,
    val message: String? = null,
)

@Serializable
data class PlanStep(
    val step: String,
    val status: String,
)

@Serializable
data class ChatItem(
    val id: String,
    @SerialName("turn_id") val turnId: String? = null,
    val role: String,
    val kind: String,
    val text: String = "",
    val title: String? = null,
    val status: String? = null,
    @SerialName("tool_name") val toolName: String? = null,
    val command: String? = null,
    val cwd: String? = null,
    val diff: String? = null,
    @SerialName("parent_tool_use_id") val parentToolUseId: String? = null,
    @SerialName("plan_steps") val planSteps: List<PlanStep> = emptyList(),
    val metadata: JsonElement? = null,
    val timestamp: String,
)

@Serializable
data class TurnTokenUsage(
    @SerialName("input_tokens") val inputTokens: ULong,
    @SerialName("cached_input_tokens") val cachedInputTokens: ULong = 0uL,
    @SerialName("output_tokens") val outputTokens: ULong,
    @SerialName("reasoning_tokens") val reasoningTokens: ULong = 0uL,
    @SerialName("total_tokens") val totalTokens: ULong,
    @SerialName("model_context_window") val modelContextWindow: ULong? = null,
    @SerialName("total_cost_usd") val totalCostUsd: Double? = null,
)

@Serializable
data class LiveRateLimit(
    val status: String,
    @SerialName("window_label") val windowLabel: String? = null,
    val utilization: Double? = null,
    @SerialName("resets_at") val resetsAt: String? = null,
)

@Serializable
data class ApprovalOption(
    val id: String,
    val label: String,
    val style: String,
)

@Serializable
data class UserInputOption(
    val label: String,
    val description: String? = null,
)

@Serializable
data class UserInputQuestion(
    val id: String,
    val header: String,
    val question: String,
    @SerialName("is_secret") val isSecret: Boolean = false,
    @SerialName("multi_select") val multiSelect: Boolean = false,
    val options: List<UserInputOption> = emptyList(),
)

@Serializable
data class ApprovalRequest(
    @SerialName("approval_id") val approvalId: String,
    @SerialName("thread_id") val threadId: String,
    @SerialName("turn_id") val turnId: String? = null,
    @SerialName("item_id") val itemId: String? = null,
    val provider: Provider,
    val kind: String,
    val title: String,
    val description: String? = null,
    val command: String? = null,
    val cwd: String? = null,
    val diff: String? = null,
    @SerialName("tool_name") val toolName: String? = null,
    @SerialName("tool_input") val toolInput: JsonElement? = null,
    val questions: List<UserInputQuestion> = emptyList(),
    val options: List<ApprovalOption> = emptyList(),
    val revision: ULong,
    @SerialName("created_at") val createdAt: String,
)

@Serializable
data class ApprovalResolution(
    val decision: String,
    val answers: Map<String, List<String>>? = null,
    @SerialName("updated_input") val updatedInput: JsonElement? = null,
    val revision: ULong? = null,
)

@Serializable
data class ThreadSnapshot(
    val thread: HarnessThreadSummary,
    val items: List<ChatItem> = emptyList(),
    @SerialName("pending_approvals") val pendingApprovals: List<ApprovalRequest> = emptyList(),
    @SerialName("latest_diff") val latestDiff: String? = null,
    @SerialName("latest_plan") val latestPlan: List<PlanStep> = emptyList(),
    @SerialName("token_usage") val tokenUsage: TurnTokenUsage? = null,
    @SerialName("rate_limit") val rateLimit: LiveRateLimit? = null,
    val epoch: String,
    val seq: ULong,
)

@Serializable
data class CookOrderProjection(
    val rank: ULong,
    @SerialName("account_id") val accountId: String,
    val provider: Provider,
    val label: String,
    @SerialName("tier_label") val tierLabel: String,
    val urgency: String,
    @SerialName("session_remaining") val sessionRemaining: Double? = null,
    @SerialName("session_5h_mode") val session5hMode: String? = null,
    @SerialName("weekly_remaining") val weeklyRemaining: Double? = null,
    val headline: String,
    @SerialName("is_active_local") val isActiveLocal: Boolean = false,
)

/** An archived session on the Mac that can be resumed as a live thread or continued in CLI. */
@Serializable
data class RemoteRecentSession(
    val id: String,
    val provider: String,
    val title: String,
    val cwd: String? = null,
    val project: String? = null,
    val model: String? = null,
    @SerialName("updated_at") val updatedAt: String? = null,
    @SerialName("resume_id") val resumeId: String,
    @SerialName("cli_resumable") val cliResumable: Boolean = true,
    @SerialName("message_count") val messageCount: Int = 0,
    val preview: String? = null,
    val status: String = "",
    @SerialName("turn_completed") val turnCompleted: Boolean = false,
    @SerialName("live_activity") val liveActivity: String? = null,
    val revision: ULong = 0uL,
) {
    /** Null when the Mac reports a provider this build does not know. */
    val providerKind: Provider?
        get() = when (provider.lowercase()) {
            "codex" -> Provider.Codex
            "claude" -> Provider.Claude
            "antigravity", "agy" -> Provider.Antigravity
            else -> null
        }

    /** True while the conversation has an active turn or subagent running on the Mac. */
    val isActive: Boolean
        get() = status.equals("active", ignoreCase = true) && !turnCompleted
}

@Serializable
data class RecentWorkspace(
    val path: String,
    val project: String = "",
    val provider: String = "",
)

@Serializable
data class ContinueFrom(
    val provider: Provider,
    @SerialName("session_id") val sessionId: String,
)

@Serializable
data class RemoteSessionTranscript(
    val id: String,
    val provider: Provider,
    val title: String,
    val cwd: String? = null,
    val project: String? = null,
    @SerialName("cli_resumable") val cliResumable: Boolean = true,
    val status: String = "",
    @SerialName("turn_completed") val turnCompleted: Boolean = false,
    @SerialName("live_activity") val liveActivity: String? = null,
    @SerialName("updated_at") val updatedAt: String? = null,
    val revision: ULong = 0uL,
    @SerialName("latest_plan") val latestPlan: List<PlanStep> = emptyList(),
    val items: List<ChatItem> = emptyList(),
    @SerialName("active_run") val activeRun: Boolean = false,
) {
    val isActive: Boolean
        get() = status.equals("active", ignoreCase = true) && !turnCompleted
}

@Serializable
data class TranscriptReply(
    val ok: Boolean = false,
    val error: String? = null,
    val transcript: RemoteSessionTranscript? = null,
)

@Serializable
data class RemoteSessionSearchHit(
    val kind: String, // "thread" | "session"
    val provider: Provider,
    @SerialName("thread_id") val threadId: String? = null,
    @SerialName("session_id") val sessionId: String? = null,
    val title: String,
    val cwd: String? = null,
    val project: String? = null,
    @SerialName("updated_at") val updatedAt: String? = null,
    @SerialName("match_role") val matchRole: String = "user",
    @SerialName("match_snippet") val matchSnippet: String = "",
    @SerialName("match_count") val matchCount: Int = 1,
    val session: RemoteRecentSession? = null,
) {
    val sessionKey: String? get() = sessionId?.let { "${provider.name.lowercase()}:$it" }
}

@Serializable
data class RemoteSessionSearchReply(
    val query: String = "",
    val hits: List<RemoteSessionSearchHit> = emptyList(),
    val truncated: Boolean = false,
)

@Serializable
data class SessionSearchEnvelope(
    val ok: Boolean = false,
    val error: String? = null,
    val search: RemoteSessionSearchReply? = null,
)

@Serializable
data class CommandAckState(
    @SerialName("command_id") val commandId: String,
    val ok: Boolean,
    val error: String? = null,
    @SerialName("thread_id") val threadId: String? = null,
    @SerialName("turn_id") val turnId: String? = null,
)

@Serializable
data class ConnectionStatus(
    val status: String = "disconnected",
    val attempt: UInt? = null,
    @SerialName("retry_in_ms") val retryInMs: ULong? = null,
    val message: String? = null,
)

@Serializable
data class MobileUiState(
    val version: ULong = 0uL,
    val connection: ConnectionStatus = ConnectionStatus(),
    val endpoint: String? = null,
    @SerialName("advertised_endpoints") val advertisedEndpoints: List<String> = emptyList(),
    val epoch: String? = null,
    val capabilities: List<ProviderCapabilities> = emptyList(),
    @SerialName("cook_order") val cookOrder: List<CookOrderProjection> = emptyList(),
    val threads: List<HarnessThreadSummary> = emptyList(),
    @SerialName("recent_sessions") val recentSessions: List<RemoteRecentSession> = emptyList(),
    @SerialName("recent_cwds") val recentCwds: List<RecentWorkspace> = emptyList(),
    @SerialName("selected_thread_id") val selectedThreadId: String? = null,
    @SerialName("active_snapshot") val activeSnapshot: ThreadSnapshot? = null,
    @SerialName("watched_session") val watchedSession: RemoteSessionTranscript? = null,
    @SerialName("pending_approvals_total") val pendingApprovalsTotal: ULong = 0uL,
    @SerialName("last_error") val lastError: String? = null,
    @SerialName("last_command_ack") val lastCommandAck: CommandAckState? = null,
    @SerialName("allow_write") val allowWrite: Boolean? = null,
    @SerialName("allow_approvals") val allowApprovals: Boolean? = null,
    @SerialName("alert_head") val alertHead: AlertCursor? = null,
    @SerialName("recent_alerts") val recentAlerts: List<MobileAlert> = emptyList(),
    @SerialName("watched_session_ended") val watchedSessionEnded: Boolean = false,
)
