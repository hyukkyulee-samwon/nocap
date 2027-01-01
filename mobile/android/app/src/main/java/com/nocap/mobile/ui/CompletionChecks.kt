package com.nocap.mobile.ui

import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.HarnessThreadSummary
import kotlinx.serialization.json.*

internal val completionFields = listOf("test", "build", "check")
internal fun JsonObject.checkResult(key: String): String? =
    get("checks")?.jsonObject?.get(key)?.jsonObject?.get("status")?.jsonPrimitive?.contentOrNull

internal fun JsonObject.checksPassed(required: List<String>): Boolean =
    get("ready")?.jsonPrimitive?.booleanOrNull == true && required.isNotEmpty() &&
        required.all { it in completionFields && checkResult(it) == "passed" }

@Composable
internal fun CompletionChecks(studio: NocapViewModel, thread: HarnessThreadSummary, close: () -> Unit) {
    val context = androidx.compose.ui.platform.LocalContext.current
    val prefs = remember(context) { context.getSharedPreferences("nocap-checks", 0) }
    val key = thread.epoch + "/" + thread.threadId
    var required by remember(key) { mutableStateOf(completionFields.filter { it in prefs.getStringSet(key,setOf("test","build")).orEmpty() }) }
    var result by remember(key) { mutableStateOf<JsonObject?>(null) }
    var loading by remember(key) { mutableStateOf(true) }
    var retry by remember { mutableIntStateOf(0) }
    LaunchedEffect(key, thread.status, thread.lastCompletedSeq, retry) {
        loading = true
        result = studio.completionChecks(thread.threadId)?.takeIf { it["epoch"]?.jsonPrimitive?.contentOrNull == thread.epoch }
        loading = false
    }
    val fresh = (result?.get("seq")?.jsonPrimitive?.contentOrNull?.toULongOrNull() ?: 0uL) >= thread.lastSeq && result != null && !loading
    AlertDialog(onDismissRequest = close, title = { Text(tr("완료 조건 확인", "Completion checks")) }, text = {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(tr("이번 작업의 실행 기록만 확인합니다. 새 명령을 실행하지 않습니다.", "Checks this turn’s recorded commands without running anything."))
            val names = listOf(tr("테스트","Tests"),tr("빌드","Build"),tr("정적 검사","Static checks"))
            completionFields.forEachIndexed { i, field ->
                val selected = field in required
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Checkbox(checked = selected, enabled = !selected || required.size > 1, onCheckedChange = {
                        required = if (selected) required - field else required + field
                        prefs.edit().putStringSet(key,required.toSet()).apply()
                    })
                    Text(names[i], Modifier.weight(1f))
                    Text(if (!fresh) "—" else when (result?.checkResult(field)) {
                        "passed" -> tr("통과","Passed")
                        "failed" -> tr("실패","Failed")
                        "stale" -> tr("수정 후 재검사 필요","Edited since check")
                        "missing" -> tr("기록 없음","No record")
                        else -> tr("결과 미확인","Unknown")
                    }, style = MaterialTheme.typography.bodySmall)
                }
            }
            Text(when {
                loading -> tr("확인 중…","Checking…")
                result == null -> tr("기록을 읽지 못했습니다","Unavailable")
                !fresh -> tr("기록이 변경됐습니다","Activity changed")
                result?.checksPassed(required) == true -> tr("선택 조건 통과","Selected checks passed")
                else -> tr("완료 미확인","Not verified")
            }, style = MaterialTheme.typography.titleSmall)
        }
    }, confirmButton = { TextButton(onClick = close) { Text(tr("닫기","Close")) } },
        dismissButton = { TextButton(onClick = { retry++ }) { Text(tr("다시 확인","Refresh")) } })
}
