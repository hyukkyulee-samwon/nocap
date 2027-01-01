package com.nocap.mobile.ui

import android.widget.Toast
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import com.nocap.mobile.core.HarnessThreadSummary
import java.text.DateFormat
import java.util.Date
import kotlinx.coroutines.launch

internal sealed interface SnoozeResult {
    data class Saved(val untilMs: Long) : SnoozeResult
    data object Disabled : SnoozeResult
    data object Changed : SnoozeResult
}

internal fun snoozeResult(status: Int, error: String?, untilMs: Long?): SnoozeResult? = when {
    status == 409 && error == "session_notifications_disabled" -> SnoozeResult.Disabled
    status == 409 && error == "snooze_changed" -> SnoozeResult.Changed
    status in 200..299 && error == null && untilMs != null && untilMs >= 0 -> SnoozeResult.Saved(untilMs)
    else -> null
}

@Composable
internal fun SessionSnoozeDialog(thread: HarnessThreadSummary, studio: NocapViewModel, korean: Boolean, dismiss: () -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var until by remember { mutableStateOf<Long?>(null) }
    var saving by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    LaunchedEffect(thread.threadId, thread.epoch) {
        until = (studio.threadSnooze(thread) as? SnoozeResult.Saved)?.untilMs
        failed = until == null
    }
    fun time(ms: Long) = DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(ms))
    fun save(minutes: Int) {
        val previous = until ?: return
        if (saving) return
        saving = true
        scope.launch {
            val result = studio.threadSnooze(thread, minutes, previous)
            val notice = when (result) {
                null -> if (korean) "저장 여부를 확인하지 못했어요. 예약 시간을 다시 확인하세요." else "Could not confirm the change. Check the reminder again."
                SnoozeResult.Disabled -> if (korean) "Mac에서 세션 완료 알림을 켠 뒤 다시 예약하세요."
                    else "Enable session completion notifications on your Mac before setting a reminder."
                SnoozeResult.Changed -> if (korean) "예약이 변경되었습니다. 다시 열어 시간을 확인하세요."
                    else "The reminder changed. Reopen it to check the time."
                is SnoozeResult.Saved -> if (result.untilMs == 0L) {
                    if (korean) "알림 예약을 취소했어요." else "Reminder cancelled."
                } else if (korean) time(result.untilMs) + "에 다시 알려드릴게요." else "Reminder set for " + time(result.untilMs)
            }
            Toast.makeText(context, notice, if (result is SnoozeResult.Saved) Toast.LENGTH_SHORT else Toast.LENGTH_LONG).show()
            dismiss()
        }
    }
    AlertDialog(
        onDismissRequest = { if (!saving) dismiss() },
        title = { Text(if (korean) "나중에 알림" else "Remind me later") },
        text = {
            Column {
                Text(if (korean) "이 시간 동안 완료 알림을 미룹니다. 승인 요청은 바로 알려드려요."
                    else "Pause completion notifications for this chat. Approval requests still arrive immediately.")
                val deadline = until
                if (failed) Text(if (korean) "예약 정보를 가져오지 못했어요." else "Could not load this reminder.")
                else if (deadline == null || saving) LinearProgressIndicator(Modifier.fillMaxWidth())
                else {
                    if (deadline > 0L) Text((if (korean) "알림 예정 " else "Scheduled for ") + time(deadline))
                    listOf(15, 60, 240).forEachIndexed { index, minutes ->
                        TextButton(modifier = Modifier.fillMaxWidth(), onClick = { save(minutes) }) {
                            Text((if (korean) listOf("15분 뒤", "1시간 뒤", "4시간 뒤") else listOf("15 min", "1 hour", "4 hours"))[index])
                        }
                    }
                    if (deadline > 0L) TextButton(modifier = Modifier.fillMaxWidth(), onClick = { save(0) }) {
                        Text(if (korean) "알림 예약 취소" else "Cancel reminder")
                    }
                }
            }
        },
        confirmButton = { TextButton(enabled = !saving, onClick = dismiss) { Text(if (korean) "닫기" else "Close") } },
    )
}
