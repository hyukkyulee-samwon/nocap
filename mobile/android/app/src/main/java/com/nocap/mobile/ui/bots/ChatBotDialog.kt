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
            it.isBlank() || it.startsWith("/") || it.contains("--- end of earlier conversation ---") ||
                it.startsWith("You are taking over this chat") || it.startsWith("Another assistant carried this chat") ||
                it.startsWith("This chat continues an earlier ")
        }
    }
    val folder = thread.cwd.orEmpty().trimEnd('/').substringAfterLast('/')
    return ChatBotForm(generation, thread.threadId, thread.epoch, thread.provider,
        listOf(folder, tr("자동화", "Automation")).filter { it.isNotBlank() }.joinToString(" · "),
        prompt.orEmpty())
}

@Composable
internal fun ChatBotDialog(initial: ChatBotForm, cwd: String, controller: BotsController, online: Boolean, close: () -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    // Keep unsaved chat text in this dialog only. Never include it in Android saved state.
    var form by remember(initial) { mutableStateOf(initial) }
    var sending by remember { mutableStateOf(false) }
    var uncertain by remember { mutableStateOf(false) }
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
                if (uncertain) Text(tr("저장을 확인하지 못했습니다. 재시도 전에 봇 목록을 확인하세요.",
                    "Save unconfirmed. Check Bots before retrying."), color = MaterialTheme.colorScheme.error)
            }
        },
        confirmButton = {
            Button(enabled = form.valid && online && !sending && !uncertain, onClick = {
                if (!sending && !uncertain) {
                    sending = true
                    scope.launch {
                        val saved = controller.saveChatBot(form)
                        sending = false
                        if (saved) {
                            Toast.makeText(context, tr("비활성 봇으로 저장했습니다", "Saved as a paused bot"), Toast.LENGTH_SHORT).show()
                            close()
                        } else uncertain = true
                    }
                }
            }) { Text(tr("검토 후 저장", "Save reviewed bot")) }
        },
        dismissButton = { TextButton(enabled = !sending, onClick = close) { Text(tr("닫기", "Close")) } },
    )
}
