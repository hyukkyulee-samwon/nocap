package com.nocap.mobile.ui

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.ChatItem
import com.nocap.mobile.core.HarnessThreadSummary
import com.nocap.mobile.core.WsClientMsg

internal enum class AttentionReason {
    Approval, Unconfirmed, Rejected, Interrupted, Failed;

    fun label() = when (this) {
        Approval -> tr("승인 대기", "Approval needed")
        Unconfirmed -> tr("전송 미확인", "Delivery unknown")
        Rejected -> tr("전송 실패", "Send failed")
        Interrupted -> tr("작업 중단", "Interrupted")
        Failed -> tr("작업 실패", "Turn failed")
    }
}

internal fun HarnessThreadSummary.attention(delivery: AttentionReason? = null): AttentionReason? = when {
    pendingApprovalCount > 0uL || status == "needs_approval" -> AttentionReason.Approval
    delivery != null -> delivery
    isInterrupted -> AttentionReason.Interrupted
    status in setOf("idle", "error", "failed") && !lastError.isNullOrBlank() -> AttentionReason.Failed
    status in setOf("error", "failed") && activeTurnId == null -> AttentionReason.Failed
    else -> null
}

internal fun TrackedCommand?.deliveryProblem(dismissedCommandId: String?): AttentionReason? = when {
    this == null || message.userTurn == null -> null
    uncertain -> AttentionReason.Unconfirmed
    ack?.ok == false && id != dismissedCommandId -> AttentionReason.Rejected
    else -> null
}

// Start after the current chat so repeated taps also reach the third and later waiting sessions.
internal fun nextAttention(
    rows: List<HarnessThreadSummary>, current: String?, problems: Map<String, AttentionReason>,
): HarnessThreadSummary? {
    if (rows.isEmpty()) return null
    val start = rows.indexOfFirst { it.threadId == current } + 1
    for (i in rows.indices) {
        val row = rows[(start + i) % rows.size]
        if (row.threadId != current && row.attention(problems[row.threadId]) != null) return row
    }
    return null
}

private val slashCommand = Regex("""^/[A-Za-z][A-Za-z0-9_:-]*(?:\s|$)""")
internal fun isCommandPrompt(text: String) = slashCommand.containsMatchIn(text.trimStart())

internal data class OriginalRequest(val text: String, val recorded: Boolean)

/** Keep transcript order and repeated identical inputs. An accepted steer can precede its echo. */
internal fun turnRequests(items: List<ChatItem>, active: String?, accepted: List<TrackedCommand>): List<OriginalRequest> {
    val requests = items.filter {
        it.kind == "message" && it.role == "user" && it.parentToolUseId.isNullOrBlank() &&
            !it.isLocal && !it.id.startsWith("hist:") && it.text.isNotBlank() && !isCommandPrompt(it.text)
    }
    val id = active ?: requests.lastOrNull()?.turnId
    val current = if (id == null) requests.takeLast(1) else requests.filter { it.turnId == id }
    val matched = HashSet<String>()
    return buildList {
        current.forEach { add(OriginalRequest(it.text, true)) }
        for (command in accepted) {
            val steer = command.message as? WsClientMsg.SteerTurn ?: continue
            if (command.ack?.ok != true || steer.expectedTurnId != id || isCommandPrompt(steer.prompt)) continue
            val echo = current.firstOrNull {
                it.id !in matched && it.id !in command.knownItemIds && it.text.trim() == steer.prompt.trim()
            }
            if (echo == null) add(OriginalRequest(steer.prompt, false)) else matched.add(echo.id)
        }
    }
}

@Composable
internal fun RequestTrail(
    thread: HarnessThreadSummary, items: List<ChatItem>, command: TrackedCommand?, draft: Draft,
    problem: AttentionReason?, skin: ProviderChatSkin, online: Boolean, privacy: Boolean, receipt: ReceiptStatus?, onCheck: () -> Unit,
) {
    if (privacy) return
    val recorded = remember(items, thread.activeTurnId, draft.acceptedSteers) { turnRequests(items, thread.activeTurnId, draft.acceptedSteers) }
    val outbound = draft.sent?.text ?: command?.message?.userTurn?.prompt?.takeIf { problem != null }
    val branch = !thread.parentThreadId.isNullOrBlank()
    if (outbound == null && (recorded.isEmpty() || (recorded.size == 1 && !branch && recorded.last().recorded))) return
    var expanded by remember(thread.threadId, thread.epoch) { mutableStateOf(false) }
    val target = (if (branch) tr("분기 · ", "Branch · ") else "") + thread.provider.label + " · " + thread.title
    val checking = problem == AttentionReason.Unconfirmed && receipt == ReceiptStatus.Checking
    val summary = if (checking) tr("전송 확인 중", "Checking delivery") else problem?.label() ?: when {
        outbound != null -> tr("전송 중", "Sending")
        !recorded.last().recorded -> tr("기록 대기", "Awaiting transcript")
        else -> tr("대화 기록", "Recorded")
    }
    val latest = outbound ?: recorded.last().text
    val tone = if (problem != null) amber() else skin.accentInk
    Surface(onClick = { expanded = true }, color = tone.copy(alpha = .07f), contentColor = tone) {
        Row(Modifier.fillMaxWidth().heightIn(min = 44.dp).padding(horizontal = 14.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Text((if (branch) tr("분기 · ", "Branch · ") else "") + summary, style = MaterialTheme.typography.labelMedium)
            Text(latest, Modifier.weight(1f),
                style = MaterialTheme.typography.bodySmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Icon(Icons.Default.ExpandMore, tr("보낸 내용 보기", "View messages"), Modifier.size(18.dp))
        }
    }
    if (expanded) AlertDialog(onDismissRequest = { expanded = false },
        title = { Text(target, style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (outbound != null) {
                    Text(when {
                        checking -> summary
                        problem == AttentionReason.Unconfirmed -> tr("전달 여부를 확인할 수 없습니다. 자동으로 다시 보내지 않습니다.",
                            "Delivery is unknown. This message will not be resent automatically.")
                        else -> summary
                    }, style = MaterialTheme.typography.labelLarge, color = tone)
                    SelectionContainer { Text(outbound) }
                }
                recorded.forEachIndexed { index, request ->
                    Text((index + 1).toString() + " · " + if (request.recorded) tr("대화에 기록됨", "In transcript")
                        else tr("접수됨 · 기록 대기", "Accepted · awaiting transcript"),
                        style = MaterialTheme.typography.labelMedium, color = skin.accentInk)
                    SelectionContainer { Text(request.text) }
                }
            }
        },
        dismissButton = {
            if (problem == AttentionReason.Unconfirmed) TextButton(onClick = { onCheck(); expanded = false }, enabled = online && !checking) {
                Text(tr("기록 다시 확인", "Check transcript"))
            }
        },
        confirmButton = { TextButton(onClick = { expanded = false }) { Text(tr("닫기", "Close")) } })
}
