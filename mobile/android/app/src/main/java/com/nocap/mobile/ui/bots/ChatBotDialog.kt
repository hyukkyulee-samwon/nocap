package com.nocap.mobile.ui.bots

import android.widget.Toast
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.tr
import com.nocap.mobile.ui.isCommandPrompt
import kotlinx.coroutines.launch
import kotlinx.serialization.json.*

internal val BotPermissions.canCreateChatBot get() = online && allowWrite && allowApprovals

internal data class ChatBotForm(
    val generation: Long,
    val threadId: String,
    val epoch: String,
    val provider: Provider,
    val name: String,
    val prompt: String,
    val minutes: String = "",
    val matchDailyLimit: Boolean = false,
) {
    val validInterval get() = minutes.isBlank() || (minutes.trim().toIntOrNull() ?: 0) in 1..43200
    val slots get() = minutes.trim().toIntOrNull()?.takeIf { it in 1..43200 }?.let { (1439 / it) + 1 } ?: 0
    val valid get() = validInterval && (!matchDailyLimit || slots in 7..96) && name.trim().length in 1..100 && name.none { it.isISOControl() } &&
        prompt.trim().length in 1..8000 && '\u0000' !in prompt

    fun wire(): String {
        require(valid)
        return buildJsonObject {
            put("epoch", epoch)
            put("provider", provider.name.lowercase())
            put("name", name.trim())
            if (matchDailyLimit) put("match_daily_limit", true)
            put("prompt", prompt.trim())
            if (minutes.isNotBlank()) put("every_mins", minutes.trim().toInt())
        }.toString()
    }
}

internal fun chatBotForm(thread: HarnessThreadSummary, items: List<ChatItem>, generation: Long): ChatBotForm {
    val prompt = items.asReversed().firstNotNullOfOrNull { item ->
        if (item.role != "user" || item.kind != "message" || !item.parentToolUseId.isNullOrBlank() ||
            item.id.startsWith("local:")) return@firstNotNullOfOrNull null
        val text = item.text.lineSequence().filterNot { it.trim().startsWith("[Attached ") }.joinToString("\n").trim()
        text.takeUnless {
            it.isBlank() || isCommandPrompt(it) || it.contains("--- end of earlier conversation ---") ||
                it.startsWith("You are taking over this chat") || it.startsWith("Another assistant carried this chat") ||
                it.startsWith("This chat continues an earlier ")
        }
    }
    val folder = thread.cwd.orEmpty().trimEnd('/').substringAfterLast('/')
    return ChatBotForm(generation, thread.threadId, thread.epoch, thread.provider,
        listOf(folder, tr("자동화", "Automation")).filter { it.isNotBlank() }.joinToString(" · "),
        prompt.orEmpty())
}

internal sealed interface ChatBotSave {
    data class Saved(val botId: String) : ChatBotSave
    data class Rejected(val code: String) : ChatBotSave
    data object Unknown : ChatBotSave
}

/** Only definite rejections may be retried directly. Never display arbitrary transport errors. */
internal fun chatBotSaveResult(reply: JsonObject): ChatBotSave {
    val ok = (reply["ok"] as? JsonPrimitive)?.booleanOrNull
    if (ok == true) {
        val id = (reply["bot_id"] as? JsonPrimitive)?.takeIf { it.isString }?.content
        return if (!id.isNullOrBlank()) ChatBotSave.Saved(id) else ChatBotSave.Unknown
    }
    if (ok != false) return ChatBotSave.Unknown
    val error = (reply["error"] as? JsonPrimitive)?.content
    return when (error) {
        "write access required", "approval access required", "insufficient_scope", "access denied" -> ChatBotSave.Rejected("insufficient_scope")
        "auth_revoked", "unauthorized" -> ChatBotSave.Rejected("pairing_changed")
        "chat_changed", "project_required", "thread_not_found", "invalid_bot_draft", "invalid_daily_limit", "bot_creation_failed" ->
            ChatBotSave.Rejected(error)
        else -> ChatBotSave.Unknown
    }
}

private fun rejectionText(code: String) = when (code) {
    "offline" -> tr("컴퓨터에 다시 연결한 뒤 저장하세요.", "Reconnect to the computer before saving.")
    "insufficient_scope" -> tr("봇을 저장하려면 쓰기와 승인 권한이 필요합니다.", "Saving requires both write and approval access.")
    "pairing_changed" -> tr("연결이 바뀌었습니다. 현재 컴퓨터를 확인하고 다시 열어 주세요.", "Pairing changed. Check the active computer and reopen this dialog.")
    "thread_not_found" -> tr("이 대화를 찾을 수 없습니다. 공유 상태를 확인하세요.", "Chat not found. Check that it is still shared.")
    "chat_changed" -> tr("대화 상태가 바뀌었습니다. 연결이 갱신되면 내용을 다시 검토하세요.", "The chat changed. Review your edits when the chat refreshes.")
    "project_required" -> tr("프로젝트 폴더를 지정한 대화에서 저장하세요.", "Choose a chat with a project folder.")
    "invalid_daily_limit" -> tr("반복 간격과 하루 한도를 확인하세요.", "Check the interval and daily cap.")
    else -> tr("저장하지 못했습니다. 이름과 지시를 확인해 주세요.", "Could not save. Check the name and task.")
}

@Composable
internal fun ChatBotDialog(initial: ChatBotForm, cwd: String, controller: BotsController, online: Boolean, latestEpoch: String?, close: () -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    // Keep unsaved chat text in this dialog only. Never include it in Android saved state.
    var form by remember(initial) { mutableStateOf(initial) }
    var sending by remember { mutableStateOf(false) }
    var result by remember(initial) { mutableStateOf<ChatBotSave?>(null) }
    val stale = latestEpoch != null && latestEpoch != form.epoch
    val uncertain = result == ChatBotSave.Unknown
    val rejected = (result as? ChatBotSave.Rejected)?.code
    AlertDialog(
        onDismissRequest = { if (!sending) close() },
        title = { Text(tr("대화로 봇 만들기", "Create bot from chat")) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(form.provider.label + " · " + cwd, style = MaterialTheme.typography.bodySmall)
                Text(tr("저장할 지시에서 민감한 내용은 지워 주세요. 읽기 전용으로 저장하고 봇 탭에서 직접 활성화합니다.",
                    "Remove sensitive details before saving. This bot starts paused and read-only. Enable it in Bots."),
                    style = MaterialTheme.typography.bodyMedium)
                OutlinedTextField(form.name, { form = form.copy(name = it) }, Modifier.fillMaxWidth(),
                    label = { Text(tr("이름", "Name")) }, enabled = !sending, singleLine = true, isError = form.name.length > 100)
                OutlinedTextField(form.prompt, { form = form.copy(prompt = it) }, Modifier.fillMaxWidth(),
                    label = { Text(tr("실행할 지시", "Task")) }, enabled = !sending, minLines = 3, maxLines = 6,
                    isError = form.prompt.length > 8000, supportingText = { Text(form.prompt.length.toString() + " / 8000") })
                OutlinedTextField(form.minutes, { form = form.copy(minutes = it, matchDailyLimit = false) }, Modifier.fillMaxWidth(),
                    label = { Text(tr("반복 간격(분) · 비우면 수동", "Minutes · blank for manual")) },
                    enabled = !sending, singleLine = true, isError = !form.validInterval,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number))
                val slots = form.slots
                if (slots > 6) {
                    Text(tr("하루 최대 " + slots + "회 중 기본 한도는 6회입니다.",
                        "Default cap is 6 of up to " + slots + " checks per day."), style = MaterialTheme.typography.bodySmall)
                    if (slots <= 96) {
                        TextButton(enabled = !sending, onClick = { form = form.copy(matchDailyLimit = !form.matchDailyLimit) }) {
                            Text(if (form.matchDailyLimit) tr("하루 " + slots + "회 선택됨 · 6회로 복원", "Cap " + slots + " · reset to 6")
                                else tr("하루 한도를 " + slots + "회로 변경", "Set cap to " + slots + " per day"))
                        }
                    }
                }
                if (uncertain) {
                    Text(tr("저장 여부를 확인하지 못했습니다. 중복 등록을 막으려면 먼저 봇 목록을 확인하세요.",
                        "Save unconfirmed. Check Bots before retrying to avoid duplicates."), color = MaterialTheme.colorScheme.error)
                    TextButton(onClick = { result = null }) {
                        Text(tr("목록 확인 완료 · 재시도 허용", "I checked the list · allow retry"))
                    }
                } else if (stale && latestEpoch != null) {
                    Text(tr("대화가 갱신되었습니다. 편집한 내용은 유지했습니다.", "Chat refreshed. Your edits are preserved."))
                    TextButton(enabled = online && !sending, onClick = {
                        form = form.copy(epoch = latestEpoch)
                        result = null
                    }) { Text(tr("현재 대화로 다시 검토", "Review with the current chat")) }
                } else if (rejected != null) Text(rejectionText(rejected), color = MaterialTheme.colorScheme.error)
            }
        },
        confirmButton = {
            Button(enabled = form.valid && online && !sending && !uncertain && !stale, onClick = {
                if (!sending && !uncertain) {
                    sending = true
                    result = null
                    scope.launch {
                        val saved = controller.saveChatBot(form)
                        sending = false
                        if (saved is ChatBotSave.Saved) {
                            Toast.makeText(context, tr("비활성 봇으로 저장했습니다", "Saved as a paused bot"), Toast.LENGTH_SHORT).show()
                            close()
                        } else result = saved
                    }
                }
            }) { Text(tr("검토 후 저장", "Save reviewed bot")) }
        },
        dismissButton = { TextButton(enabled = !sending, onClick = close) { Text(tr("닫기", "Close")) } },
    )
}
