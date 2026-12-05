package com.nocap.mobile.ui

import androidx.annotation.StringRes
import androidx.compose.runtime.Composable
import androidx.compose.ui.res.stringResource
import com.nocap.mobile.R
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

internal fun isRunningStatus(status: String?) = status in setOf("in_progress", "inProgress", "running")

/** A word for an item status, or null when there is nothing worth showing. */
@Composable
internal fun statusLabel(status: String?): String? = when (status) {
    null, "" -> null
    "in_progress", "inProgress", "running" -> stringResource(R.string.status_running)
    "completed", "done", "success" -> stringResource(R.string.status_done)
    "failed", "error" -> stringResource(R.string.status_failed)
    "declined", "denied", "rejected" -> stringResource(R.string.status_declined)
    "cancelled", "canceled", "interrupted" -> stringResource(R.string.status_stopped)
    "pending" -> stringResource(R.string.status_pending)
    else -> SettingsRules.prettify(status)
}

@Composable
internal fun threadStatusLabel(status: String): String? = when (status) {
    "running" -> stringResource(R.string.thread_running)
    "needs_approval" -> stringResource(R.string.needs_approval)
    "stopping" -> stringResource(R.string.thread_stopping)
    "error" -> stringResource(R.string.thread_error)
    else -> null
}

@Composable
internal fun connectionLabel(connection: ConnectionStatus): String = when (connection.status) {
    "connected" -> stringResource(R.string.connection_connected)
    "connecting" -> stringResource(R.string.connection_connecting)
    "reconnecting" -> stringResource(R.string.connection_reconnecting,
        (connection.attempt ?: 1u).toInt(), ceil((connection.retryInMs ?: 0uL).toDouble() / 1000).toInt())
    "auth_revoked" -> stringResource(R.string.connection_revoked)
    "update_required" -> stringResource(R.string.connection_update_required)
    "error" -> stringResource(R.string.connection_error)
    "disconnected" -> stringResource(R.string.connection_disconnected)
    else -> SettingsRules.prettify(connection.status)
}

/** Turns a wire error code from the Mac into a sentence. Text that is already a sentence passes through. */
@Composable
internal fun errorText(raw: String): String {
    val id = when (raw.trim()) {
        "thread_not_found" -> R.string.error_thread_not_found
        "turn_active" -> R.string.error_turn_active
        "turn_mismatch" -> R.string.error_turn_mismatch
        "thread_initializing" -> R.string.error_thread_initializing
        "thread_already_open" -> R.string.error_thread_already_open
        "session_unavailable", "resume_id_mismatch" -> R.string.error_session_unavailable
        "unsupported_provider", "settings_provider_mismatch" -> R.string.error_unsupported_provider
        "steer_unsupported" -> R.string.error_steer_unsupported
        "interrupt_unsupported" -> R.string.error_interrupt_unsupported
        "approval_expired" -> R.string.error_approval_expired
        "invalid_answers", "missing_answers" -> R.string.error_invalid_answers
        "permission_denied", "forbidden", "unrequested_permissions" -> R.string.error_forbidden
        "rpc_timeout" -> R.string.error_timeout
        "transport_closed", "shutdown", "restart_required" -> R.string.error_mac_restarting
        "command_id_conflict", "invalid_command", "invalid_approval_decision" -> R.string.error_invalid_command
        "Could not reach pairing endpoint" -> R.string.pairing_error_unreachable
        else -> null
    }
    return if (id != null) stringResource(id) else raw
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

/** "Reasoning" for Codex, "Thinking" for Claude and "Thought" for Antigravity, as each product calls it. */
@Composable
internal fun reasoningLabel(provider: Provider): String = stringResource(
    when (provider) {
        Provider.Codex -> R.string.reasoning_codex
        Provider.Claude -> R.string.reasoning_claude
        Provider.Antigravity -> R.string.reasoning_antigravity
    }
)

/** Short chip label; the full product name is [Provider.label]. */
internal fun Provider.shortLabel(): String = when (this) {
    Provider.Codex -> "Codex"
    Provider.Claude -> "Claude"
    Provider.Antigravity -> "AGY"
}
