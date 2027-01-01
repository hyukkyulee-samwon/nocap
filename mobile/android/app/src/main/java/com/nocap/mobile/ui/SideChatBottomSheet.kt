package com.nocap.mobile.ui

import androidx.compose.foundation.layout.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowUpward
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import com.nocap.mobile.R
import com.nocap.mobile.core.MobileUiState
import com.nocap.mobile.core.Provider

internal fun SideChatSession.questionState(initial: MutableState<String>, draftFor: (String) -> Draft): MutableState<String> =
    threadId?.let { draftFor(it).plainText } ?: initial

/** The sheet can only submit plain text. The full composer owns files and next-turn overrides. */
internal fun SideChatSession.followUpPrompt(draft: Draft): String? =
    if (existingDraft || draft.attachments.isNotEmpty() || draft.hasTurnSettings) null
    else ComposerRules.promptForSend(draft.text)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun SideChatBottomSheet(
    side: SideChatSession, state: MobileUiState, studio: NocapViewModel, skin: ProviderChatSkin,
    canWrite: Boolean, lastSyncedAt: Long?, now: Long, live: Boolean, privateMode: Boolean, onInsert: (String) -> Unit,
) {
    val id = side.threadId
    val snapshot = state.activeSnapshot?.takeIf { id != null && it.thread.threadId == id && state.selectedThreadId == id }
    val thread = state.threads.find { it.threadId == id } ?: snapshot?.thread
    val capability = state.capabilities.find { it.provider == side.parent.provider }
    val items = remember(snapshot?.items) { snapshot?.items.orEmpty().filterNot { it.id.startsWith("hist:") } }
    val transcript = remember(snapshot, items) { snapshot?.copy(items = items) }
    val reply = remember(items) {
        items.lastOrNull { it.kind == "message" && it.role == "assistant" && it.text.isNotBlank() }?.text
    }
    val initial = rememberSaveable(side.parent.threadId, id) { mutableStateOf(if (id == null) side.initialQuestion else "") }
    var question by side.questionState(initial, studio::draft)
    val needsReview = id != null && side.followUpPrompt(studio.draft(id)) == null
    val command = studio.sideCommand
    val ack = command?.ack
    val idle = id == null || (snapshot != null && thread != null && thread.activeTurnId == null && thread.status in setOf("idle", "error"))
    val usable = canWrite && capability?.available == true
    ModalBottomSheet(onDismissRequest = studio::dismissSideChat,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true), containerColor = skin.sheet, contentColor = skin.ink) {
        Column(Modifier.fillMaxWidth().fillMaxHeight(.88f).imePadding().padding(horizontal = 16.dp, vertical = 6.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp)) {
            val provider = side.parent.provider
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text(sideChatTitle(provider), style = MaterialTheme.typography.titleLarge)
                    Text(sideChatHint(provider), color = skin.inkMuted, style = MaterialTheme.typography.labelMedium)
                }
                TextButton(onClick = { id?.let(studio::selectThread) }, enabled = id != null && state.selectedThreadId == id) {
                    Text(stringResource(R.string.side_full_screen))
                }
            }
            if (thread != null) ChatRuntimeBanner(skin, state.connection, lastSyncedAt, now, thread.cwd, thread.updatedAt,
                thread = thread, items = items, plan = snapshot?.latestPlan.orEmpty(), approvals = snapshot?.pendingApprovals.orEmpty(),
                usage = snapshot?.tokenUsage)
            HorizontalDivider(color = skin.divider)
            if (id != null) ChatCanvas(transcript, skin, Modifier.weight(1f), live = live, privateMode = privateMode, loadAttachment = studio.attachmentFiles) else {
                Box(Modifier.fillMaxWidth().weight(1f), contentAlignment = Alignment.Center) {
                    if (command != null && ack == null) CircularProgressIndicator(color = skin.accentInk)
                    else Text(stringResource(R.string.side_context), color = skin.inkMuted)
                }
            }
            if (reply != null) TextButton(onClick = { onInsert(reply) }) { Text(stringResource(R.string.side_insert)) }
            val error = if (ack != null && !ack.ok) ack.error ?: stringResource(R.string.command_declined) else thread?.lastError
            if (error != null) Text(errorText(error), color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall)
            if (needsReview) Text(stringResource(R.string.side_review_draft), color = skin.inkMuted, style = MaterialTheme.typography.bodySmall)
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                OutlinedTextField(question, { question = it }, Modifier.weight(1f), maxLines = 4,
                    readOnly = command != null && ack == null,
                    placeholder = {
                        Text(stringResource(if (provider == Provider.Codex) R.string.side_question_codex else R.string.side_question))
                    })
                val turn = thread?.activeTurnId
                val canStop = canWrite && capability?.supportsInterrupt == true && thread?.status != "stopping"
                if (id != null && turn != null) {
                    IconButton(onClick = { studio.interruptTurn(id, turn) }, enabled = canStop) {
                        Icon(Icons.Default.Stop, stringResource(R.string.stop))
                    }
                } else {
                    FilledIconButton(onClick = { studio.sendSideQuestion(question) }, enabled = usable && idle && !needsReview && question.isNotBlank()) {
                        Icon(Icons.Default.ArrowUpward, stringResource(R.string.send))
                    }
                }
            }
        }
    }
}
