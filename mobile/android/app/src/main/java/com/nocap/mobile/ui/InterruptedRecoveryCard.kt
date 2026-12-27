@file:OptIn(androidx.compose.foundation.layout.ExperimentalLayoutApi::class)

package com.nocap.mobile.ui

import androidx.annotation.StringRes
import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowForward
import androidx.compose.material.icons.filled.ExpandLess
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import java.util.UUID
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.jsonObject

/**
 * Pure, JVM-testable rules for manual interrupted session recovery:
 * - Never auto-resends on mount or reconnect
 * - Mints a fresh non-empty UUID `command_id` on explicit user action, except to retry one that was never confirmed
 * - Strictly gates Resume and Dismiss mutations on `canWrite` (`View only` sees summary + disabled controls)
 */
internal object RecoveryRules {
    private val extraErrorCodes = mapOf(
        "not_interrupted" to R.string.error_not_interrupted,
        "preview_required" to R.string.error_relay_preview_required,
        "preview_mismatch" to R.string.error_relay_preview_mismatch,
        "target_protected_capacity" to R.string.error_target_protected_capacity,
        "target_banked_reset_required" to R.string.error_target_banked_reset_required,
        "target_not_ready" to R.string.error_target_not_ready,
        "recovery_requires_https" to R.string.recovery_requires_https,
        "recovery_load_failed" to R.string.recovery_load_failed,
    )

    fun markerFor(thread: HarnessThreadSummary): String? =
        thread.effectiveInterruptedReason?.let { "${thread.epoch}:${thread.lastSeq}:$it" }

    /** A GET belongs to one interruption from the moment it starts, including any error it returns. */
    fun forThread(thread: HarnessThreadSummary, state: ThreadRecoveryState?): ThreadRecoveryState {
        val marker = state?.dismissedMarker ?: state?.loadedMarker
        if (state == null || (!state.resuming && !state.dismissing && marker != null && marker != markerFor(thread))) {
            return ThreadRecoveryState(thread.threadId, thread.provider, fallbackReason = thread.effectiveInterruptedReason)
        }
        return state
    }

    fun workspaceMaxHeight(cardHeight: Dp): Dp = minOf(160.dp, cardHeight / 2)

    fun isInterruptedCode(raw: String?): Boolean =
        raw?.trim()?.substringBefore(':')?.trim() in KNOWN_INTERRUPTED_REASONS

    fun shouldDisplayCard(thread: HarnessThreadSummary?, state: ThreadRecoveryState?): Boolean {
        if (thread == null || !thread.isInterrupted) return false
        val marker = markerFor(thread)
        if (state?.dismissed == true && (state.dismissedMarker == null || state.dismissedMarker == marker)) {
            return false
        }
        return true
    }

    /**Read-only recovery fetch (`GET .../recovery`) never mutates or resends a turn.*/
    fun shouldAutoFetchContext(
        online: Boolean,
        thread: HarnessThreadSummary?,
        state: ThreadRecoveryState?,
    ): Boolean {
        if (!online || thread == null || !shouldDisplayCard(thread, state)) return false
        val current = forThread(thread, state)
        if (current.loading || current.resuming || current.dismissing) return false
        return current.error == null && (current.context == null || current.loadedMarker != markerFor(thread))
    }

    fun canRefresh(state: ThreadRecoveryState): Boolean =
        !state.loading && !state.resuming && !state.dismissing && !state.dismissed

    fun canResume(canWrite: Boolean, state: ThreadRecoveryState): Boolean =
        canWrite && state.allowWrite && !state.loading && !state.resuming && !state.dismissing && !state.dismissed

    fun canDismiss(canWrite: Boolean, state: ThreadRecoveryState): Boolean =
        canWrite && state.allowWrite && !state.loading && !state.resuming && !state.dismissing && !state.dismissed

    fun isViewOnly(canWrite: Boolean, state: ThreadRecoveryState): Boolean =
        !state.allowWrite || (!canWrite && !state.loading && !state.resuming && !state.dismissing && !state.offline)

    fun resolvePrompt(customPrompt: String?, suggestedPrompt: String?): String =
        customPrompt?.trim()?.takeIf { it.isNotEmpty() }
            ?: suggestedPrompt?.trim()?.takeIf { it.isNotEmpty() }
            ?: DEFAULT_SUGGESTED_RESUME_PROMPT

    /**
     * The id of the unconfirmed attempt when this is the same request again, so the Mac answers it once.
     * The Mac refuses an id it has seen with another prompt, so an edited prompt needs a new one.
     */
    fun retryCommandId(state: ThreadRecoveryState, customPrompt: String?): String? = state.lastCommandId?.takeIf {
        state.unconfirmedPrompt != null &&
            state.unconfirmedPrompt == resolvePrompt(customPrompt, state.context?.suggestedResumePrompt)
    }

    /** A bare 5xx comes from the tunnel, not the Mac, and says nothing about whether the request got through. */
    fun isUnconfirmed(error: String?): Boolean = error?.startsWith("http_5") == true

    fun buildRecoverRequest(
        customPrompt: String?,
        suggestedPrompt: String?,
        commandId: String = UUID.randomUUID().toString(),
    ): ThreadRecoverReq {
        val cleanId = commandId.trim()
        require(cleanId.isNotEmpty()) { "command_id must not be blank" }
        return ThreadRecoverReq(
            prompt = resolvePrompt(customPrompt, suggestedPrompt),
            commandId = cleanId,
        )
    }

    fun decodeContext(json: JsonObject): ThreadRecoveryContext {
        if (json["ok"] == JsonPrimitive(false)) {
            val err = (json["error"] as? JsonPrimitive)?.content
                ?: (json["message"] as? JsonPrimitive)?.content
                ?: "recovery_load_failed"
            throw IllegalArgumentException(err)
        }
        val target = json["recovery"] ?: json["context"] ?: json
        return WireJson.decodeFromJsonElement(target)
    }

    fun decodeContextJson(raw: String): ThreadRecoveryContext =
        decodeContext(WireJson.parseToJsonElement(raw).jsonObject)

    fun decodeRecoverReply(json: JsonObject): ThreadRecoverReply {
        val target = json["reply"] ?: json
        return WireJson.decodeFromJsonElement(target)
    }

    fun decodeRecoverReplyJson(raw: String): ThreadRecoverReply =
        decodeRecoverReply(WireJson.parseToJsonElement(raw).jsonObject)

    @StringRes
    fun reasonLabelRes(reason: String?): Int = when (reason?.trim()?.substringBefore(':')?.trim()) {
        "interrupted_by_restart" -> R.string.recovery_reason_restart
        "transport_closed" -> R.string.recovery_reason_transport
        else -> R.string.recovery_reason_generic
    }

    @StringRes
    fun errorResId(raw: String?): Int? {
        val text = raw?.trim()?.takeIf { it.isNotEmpty() } ?: return null
        val head = text.substringBefore(": ").trim()
        return extraErrorCodes[text] ?: extraErrorCodes[head] ?: ErrorRules.resId(text)
    }
}

@Composable
internal fun recoveryErrorText(raw: String): String {
    RecoveryRules.errorResId(raw)?.let { return stringResource(it) }
    return errorText(raw)
}

private val recoveryCardShape = RoundedCornerShape(10.dp)

@Composable
internal fun InterruptedRecoveryCard(
    state: ThreadRecoveryState,
    skin: ProviderChatSkin,
    canWrite: Boolean,
    onRefresh: () -> Unit,
    onResume: (String?) -> Unit,
    onDismiss: () -> Unit,
) {
    if (state.dismissed) return
    val tokens = instrumentTokens(skin.dark)
    val cardMaxHeight = LocalConfiguration.current.screenHeightDp.dp / 2
    val context = state.context
    val canRefresh = RecoveryRules.canRefresh(state)
    val canResume = RecoveryRules.canResume(canWrite, state)
    val canDismiss = RecoveryRules.canDismiss(canWrite, state)
    val viewOnly = RecoveryRules.isViewOnly(canWrite, state)

    var showWorkspace by rememberSaveable(state.threadId) { mutableStateOf(false) }
    var editingPrompt by rememberSaveable(state.threadId) { mutableStateOf(false) }
    var promptDraft by rememberSaveable(state.threadId, state.suggestedPrompt) {
        mutableStateOf(state.suggestedPrompt)
    }

    CompositionLocalProvider(LocalInstrumentTokens provides tokens) {
        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 6.dp),
            shape = recoveryCardShape,
            color = tokens.surface,
            contentColor = tokens.ink,
            border = BorderStroke(1.dp, tokens.border),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .animateContentSize()
                    .heightIn(max = cardMaxHeight)
                    .verticalScroll(rememberScrollState())
                    .padding(12.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.Top,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    FlowRow(
                        modifier = Modifier
                            .weight(1f)
                            .padding(top = 4.dp),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            HardwareLed(color = tokens.signalOrange, lit = true, size = 8.dp)
                            InstrumentLabel(
                                text = stringResource(R.string.recovery_card_label),
                                color = tokens.ink,
                            )
                        }
                        Pill(
                            text = stringResource(RecoveryRules.reasonLabelRes(state.effectiveReason)),
                            color = amber(),
                        )
                        if (context?.canResumeNative == true) {
                            Pill(
                                text = stringResource(R.string.recovery_same_session_badge),
                                color = skin.accentInk,
                            )
                        }
                    }
                    IconButton(
                        onClick = onRefresh,
                        enabled = canRefresh,
                        modifier = Modifier.size(28.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Default.Refresh,
                            contentDescription = stringResource(R.string.recovery_refresh),
                            modifier = Modifier.size(16.dp),
                            tint = if (canRefresh) tokens.mutedInk else tokens.mutedInk.copy(alpha = 0.45f),
                        )
                    }
                }

                Text(
                    text = stringResource(
                        if (context?.staleApprovalsCleared == true) R.string.recovery_approvals_cleared
                        else R.string.recovery_manual_notice
                    ),
                    style = MaterialTheme.typography.bodySmall,
                    color = tokens.mutedInk,
                )

                if (state.loading) {
                    LinearProgressIndicator(
                        modifier = Modifier.fillMaxWidth(),
                        color = tokens.signalOrange,
                        trackColor = tokens.well,
                    )
                    if (context == null) {
                        Text(
                            text = stringResource(R.string.recovery_loading),
                            style = MaterialTheme.typography.labelSmall,
                            color = tokens.mutedInk,
                        )
                    }
                }

                val lastPrompt = context?.lastPromptPreview?.takeIf { it.isNotBlank() }
                if (lastPrompt != null) {
                    InstrumentWell(
                        padding = PaddingValues(horizontal = 10.dp, vertical = 7.dp),
                        spacing = 3.dp,
                    ) {
                        InstrumentLabel(
                            text = stringResource(R.string.recovery_last_prompt),
                            color = tokens.mutedInk,
                        )
                        Text(
                            text = if (state.privacy) stringResource(R.string.recovery_privacy_masked) else lastPrompt,
                            style = MaterialTheme.typography.bodySmall,
                            color = if (state.privacy) tokens.mutedInk else tokens.ink,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }

                val workspace = context?.workspace
                if (workspace != null && !state.privacy) {
                    val hasGitDetails = workspace.gitStatusShort.isNotEmpty() || !workspace.gitDiffStat.isNullOrBlank()
                    val branchSummary = listOfNotNull(
                        workspace.gitBranch?.takeIf { it.isNotBlank() },
                        workspace.gitRevision?.takeIf { it.isNotBlank() }?.take(8),
                    ).joinToString("@")
                    val dirtySummary = if (workspace.dirtyFiles > 0) {
                        stringResource(R.string.recovery_workspace_dirty, workspace.dirtyFiles)
                    } else {
                        stringResource(R.string.recovery_workspace_clean)
                    }

                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .then(
                                if (hasGitDetails) {
                                    Modifier.clickable(role = Role.Button) { showWorkspace = !showWorkspace }
                                } else Modifier
                            )
                            .padding(vertical = 2.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        FlowRow(Modifier.weight(1f), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            InstrumentLabel(
                                text = stringResource(R.string.recovery_workspace_label),
                                color = tokens.mutedInk,
                            )
                            if (branchSummary.isNotEmpty()) {
                                Text(
                                    text = branchSummary,
                                    style = NocapTypography.labelSmall,
                                    color = tokens.ink,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            Text(
                                text = dirtySummary,
                                style = NocapTypography.labelSmall,
                                color = if (workspace.dirtyFiles > 0) skin.accentInk else tokens.mutedInk,
                            )
                        }
                        if (hasGitDetails) {
                            Icon(
                                imageVector = if (showWorkspace) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                                contentDescription = null,
                                modifier = Modifier.size(16.dp),
                                tint = tokens.mutedInk,
                            )
                        }
                    }

                    if (showWorkspace && hasGitDetails) {
                        InstrumentWell(
                            modifier = Modifier.heightIn(max = RecoveryRules.workspaceMaxHeight(cardMaxHeight))
                                .verticalScroll(rememberScrollState()),
                            padding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
                            spacing = 4.dp,
                        ) {
                            if (workspace.gitStatusShort.isNotEmpty()) {
                                Text(
                                    text = remember(workspace.gitStatusShort) { workspace.gitStatusShort.joinToString("\n") },
                                    fontFamily = FontFamily.Monospace,
                                    style = MaterialTheme.typography.bodySmall.copy(fontSize = 11.5.sp, lineHeight = 16.sp),
                                    color = tokens.ink,
                                )
                            }
                            val diffStat = workspace.gitDiffStat?.trim()?.takeIf { it.isNotEmpty() }
                            if (diffStat != null) {
                                Text(
                                    text = diffStat,
                                    fontFamily = FontFamily.Monospace,
                                    style = MaterialTheme.typography.bodySmall.copy(fontSize = 11.5.sp, lineHeight = 16.sp),
                                    color = tokens.mutedInk,
                                )
                            }
                        }
                    }
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    InstrumentLabel(
                        text = stringResource(R.string.recovery_prompt_label),
                        color = tokens.mutedInk,
                    )
                    TextButton(
                        onClick = { editingPrompt = !editingPrompt },
                        enabled = !state.resuming && !state.dismissing,
                        contentPadding = PaddingValues(horizontal = 8.dp, vertical = 0.dp),
                        modifier = Modifier.heightIn(min = 28.dp),
                    ) {
                        Text(
                            text = stringResource(
                                if (editingPrompt) R.string.recovery_hide_prompt else R.string.recovery_edit_prompt
                            ),
                            style = MaterialTheme.typography.labelSmall,
                            color = skin.accentInk,
                        )
                    }
                }

                if (editingPrompt) {
                    OutlinedTextField(
                        value = promptDraft,
                        onValueChange = { promptDraft = it },
                        modifier = Modifier.fillMaxWidth(),
                        enabled = canResume,
                        minLines = 2,
                        maxLines = 5,
                        textStyle = MaterialTheme.typography.bodySmall,
                    )
                }

                state.error?.let { rawErr ->
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            text = recoveryErrorText(rawErr),
                            modifier = Modifier.weight(1f),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.error,
                            maxLines = 3,
                            overflow = TextOverflow.Ellipsis,
                        )
                        TextButton(
                            onClick = onRefresh,
                            enabled = canRefresh,
                            contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                        ) {
                            Text(stringResource(R.string.relay_retry), style = MaterialTheme.typography.labelSmall)
                        }
                    }
                }

                if (viewOnly) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Default.Lock,
                            contentDescription = null,
                            modifier = Modifier.size(14.dp),
                            tint = amber(),
                        )
                        Text(
                            text = stringResource(R.string.recovery_view_only_notice),
                            style = MaterialTheme.typography.bodySmall,
                            color = amber(),
                        )
                    }
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    InstrumentKey(
                        onClick = {
                            if (canResume) {
                                onResume(RecoveryRules.resolvePrompt(promptDraft, state.suggestedPrompt))
                            }
                        },
                        modifier = Modifier.weight(1f),
                        enabled = canResume,
                        primary = true,
                    ) {
                        if (state.resuming) {
                            CircularProgressIndicator(
                                modifier = Modifier.size(16.dp),
                                strokeWidth = 2.dp,
                                color = LocalContentColor.current,
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = stringResource(R.string.recovery_resuming),
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                            )
                        } else {
                            Icon(
                                imageVector = Icons.AutoMirrored.Filled.ArrowForward,
                                contentDescription = null,
                                modifier = Modifier.size(16.dp),
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = stringResource(R.string.recovery_resume_action),
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }

                    InstrumentKey(
                        onClick = {
                            if (canDismiss) onDismiss()
                        },
                        enabled = canDismiss,
                        primary = false,
                    ) {
                        if (state.dismissing) {
                            CircularProgressIndicator(
                                modifier = Modifier.size(14.dp),
                                strokeWidth = 2.dp,
                                color = LocalContentColor.current,
                            )
                        } else {
                            Text(text = stringResource(R.string.dismiss), maxLines = 1)
                        }
                    }
                }
            }
        }
    }
}
