package com.nocap.mobile.ui

import androidx.annotation.StringRes
import androidx.compose.runtime.Composable
import androidx.compose.ui.res.stringResource
import com.nocap.mobile.R
import com.nocap.mobile.core.ApprovalRequest
import com.nocap.mobile.core.ConnectionStatus
import com.nocap.mobile.core.PairingFormatException
import com.nocap.mobile.core.PairingProblem
import com.nocap.mobile.core.Provider
import kotlin.math.ceil

/** Human name for a setting value. Wire slugs such as `workspace-write` never reach the screen. */
@Composable
internal fun valueLabel(value: String): String {
    val id = when (value) {
        "minimal" -> R.string.value_minimal
        "low" -> R.string.value_low
        "medium" -> R.string.value_medium
        "high" -> R.string.value_high
        "xhigh" -> R.string.value_xhigh
        "max" -> R.string.value_max
        "ultra" -> R.string.value_ultra
        "priority", "fast" -> R.string.value_fast
        "ultrafast" -> R.string.value_ultrafast
        "flex" -> R.string.value_flex
        "read-only" -> R.string.value_read_only
        "workspace-write" -> R.string.value_workspace
        "danger-full-access" -> R.string.value_full_access
        "on-request" -> R.string.value_on_request
        "on-failure" -> R.string.value_on_failure
        "untrusted" -> R.string.value_untrusted
        "never" -> R.string.value_never
        "default" -> R.string.value_default
        "acceptEdits", "accept-edits" -> R.string.value_accept_edits
        "plan" -> R.string.value_plan
        "auto" -> R.string.value_auto
        "dontAsk" -> R.string.value_dont_ask
        "bypassPermissions" -> R.string.value_bypass
        "persistent" -> R.string.value_persistent
        "manual" -> R.string.value_manual
        else -> null
    }
    return if (id != null) stringResource(id) else SettingsRules.prettify(value)
}

/** One line on what a dangerous value does, shown in the option list and the confirmation. */
@Composable
internal fun dangerNote(value: String): String = stringResource(
    when (value) {
        "danger-full-access" -> R.string.danger_full_access
        "never", "auto" -> R.string.danger_never
        "bypassPermissions" -> R.string.danger_bypass
        else -> R.string.danger_dont_ask
    }
)

/** Codex names its requests after its own protocol, which tells the user nothing. The others say what they ask for. */
@StringRes
internal fun approvalTitle(request: ApprovalRequest): Int? = if (request.provider != Provider.Codex) null else when (request.kind) {
    "command_execution" -> R.string.approval_run_command
    "file_change" -> R.string.approval_change_files
    "permissions" -> R.string.approval_permissions
    "user_input" -> R.string.approval_question
    "mcp_elicitation" -> R.string.approval_mcp_input
    else -> null
}

private val runningStatuses = setOf("in_progress", "inprogress", "running", "active")
internal fun isRunningStatus(status: String?) = status?.lowercase() in runningStatuses

@StringRes
internal fun unsuccessfulStatusRes(status: String?): Int? = when (status?.lowercase()) {
    "failed", "error" -> R.string.status_failed
    "declined", "denied", "rejected" -> R.string.status_declined
    "cancelled", "canceled", "interrupted", "stopped" -> R.string.status_stopped
    else -> null
}

/** A word for an item status, or null when there is nothing worth showing. */
@Composable
internal fun statusLabel(status: String?): String? = when (status?.lowercase()) {
    null, "" -> null
    in runningStatuses -> stringResource(R.string.status_running)
    "completed", "done", "success" -> stringResource(R.string.status_done)
    "pending" -> stringResource(R.string.status_pending)
    else -> unsuccessfulStatusRes(status)?.let { stringResource(it) } ?: SettingsRules.prettify(status)
}

@Composable
internal fun threadStatusLabel(status: String): String? = when (status.lowercase()) {
    in runningStatuses -> stringResource(R.string.thread_running)
    "needs_approval" -> stringResource(R.string.needs_approval)
    "stopping" -> stringResource(R.string.thread_stopping)
    "error" -> stringResource(R.string.thread_error)
    else -> null
}

@StringRes
internal fun statusBadgeRes(status: AgentInboxStatus): Int = when (status) {
    AgentInboxStatus.NeedsYou -> R.string.status_needs_you
    AgentInboxStatus.Working -> R.string.status_working
    AgentInboxStatus.DoneUnread -> R.string.status_done_unread
    AgentInboxStatus.Idle -> R.string.status_idle
}

/** The word on a thread's or a project's status badge. */
@Composable
internal fun statusBadgeLabel(status: AgentInboxStatus): String = stringResource(statusBadgeRes(status))

@Composable
internal fun connectionLabel(connection: ConnectionStatus): String = when (connection.status) {
    "connected" -> stringResource(R.string.connection_connected)
    "connecting" -> stringResource(R.string.connection_connecting)
    "reconnecting" -> stringResource(R.string.connection_reconnecting,
        (connection.attempt ?: 1u).toInt(), ceil((connection.retryInMs ?: 0uL).toDouble() / 1000).toInt())
    "auth_revoked" -> stringResource(R.string.connection_revoked)
    "update_required" -> stringResource(R.string.connection_update_required)
    "repair_required" -> stringResource(R.string.connection_repair_required)
    "error" -> stringResource(R.string.connection_error)
    "disconnected" -> stringResource(R.string.connection_disconnected)
    else -> SettingsRules.prettify(connection.status)
}

/**
 * Turns a wire error code from the Mac into a sentence. A code this build has
 * no sentence for is named in a generic one, never shown as a bare slug. Text
 * that is already a sentence passes through.
 */
@Composable
internal fun errorText(raw: String): String {
    ErrorRules.resId(raw)?.let { return stringResource(it) }
    return ErrorRules.unknownCode(raw)?.let { stringResource(R.string.error_generic_code, it) } ?: raw
}

@StringRes
internal fun pairingProblemRes(failure: IllegalArgumentException): Int = when ((failure as? PairingFormatException)?.problem) {
    PairingProblem.NotPairingLink -> R.string.pairing_error_not_link
    PairingProblem.MissingParameters, PairingProblem.DuplicateParameter, PairingProblem.MissingCode ->
        R.string.pairing_error_incomplete
    PairingProblem.UnsupportedVersion -> R.string.pairing_error_version
    PairingProblem.InvalidEndpoint, PairingProblem.EndpointShape -> R.string.pairing_error_endpoint
    PairingProblem.InsecureEndpoint -> R.string.pairing_error_insecure
    PairingProblem.EndpointScheme -> R.string.pairing_error_scheme
    PairingProblem.MalformedLink, null -> R.string.pairing_error_malformed
}

/** A length of time as a sentence and its numbers: "42s", "3m 20s" or "1h 2m". */
internal fun durationParts(seconds: Long): Pair<Int, List<Long>> = when {
    seconds < 60 -> R.string.duration_seconds to listOf(seconds)
    seconds < 3_600 -> R.string.duration_minutes to listOf(seconds / 60, seconds % 60)
    else -> R.string.duration_hours to listOf(seconds / 3_600, seconds / 60 % 60)
}

@Composable
internal fun durationLabel(seconds: Long): String {
    val (id, numbers) = durationParts(seconds)
    return stringResource(id, *numbers.toTypedArray())
}

/** A step on one line: what the agent itself calls it, or else the kind of step and what it is about. */
@Composable
internal fun stepLabel(step: StepSummary, running: Boolean = false): String =
    step.say ?: listOfNotNull(step.tool ?: step.word(running)?.let { stringResource(it) }, step.detail).joinToString(" ")

/** "Reasoning" for Codex, "Thinking" for Claude and "Thought" for Antigravity, as each product calls it. */
@Composable
internal fun reasoningLabel(provider: Provider): String = stringResource(
    when (provider) {
        Provider.Codex -> R.string.reasoning_codex
        Provider.Claude -> R.string.reasoning_claude
        Provider.Antigravity -> R.string.reasoning_antigravity
    }
)

/** The side chat under the command that opens it: a /side conversation in Codex, a /btw question in Claude and Antigravity. */
@Composable
internal fun sideChatTitle(provider: Provider): String =
    stringResource(if (provider == Provider.Codex) R.string.side_chat_codex else R.string.side_chat_btw)

/** What each provider's side chat is, in the terms its own app uses. */
@Composable
internal fun sideChatHint(provider: Provider): String = stringResource(
    when (provider) {
        Provider.Codex -> R.string.side_hint_codex
        Provider.Claude -> R.string.side_hint_claude
        Provider.Antigravity -> R.string.side_hint_agy
    }
)

/** Short chip label; the full product name is [Provider.label]. */
internal fun Provider.shortLabel(): String = when (this) {
    Provider.Codex -> "Codex"
    Provider.Claude -> "Claude"
    Provider.Antigravity -> "AGY"
}
