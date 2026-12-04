package com.nocap.mobile.ui

import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.key.*
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.*

@Composable
internal fun Composer(
    thread: HarnessThreadSummary, capability: ProviderCapabilities?, online: Boolean,
    settings: ProviderSettings?, studio: NocapViewModel,
) {
    var value by rememberSaveable(thread.threadId, stateSaver = TextFieldValue.Saver) { mutableStateOf(TextFieldValue()) }
    val turn = thread.activeTurnId
    val running = turn != null || thread.status in setOf("running", "stopping", "needs_approval")
    val canSubmit = online && capability?.available == true && value.text.isNotBlank() &&
        (!running || (capability.supportsSteer && turn != null && thread.status != "stopping"))

    fun submit() {
        if (!canSubmit) return
        val queued = if (running && turn != null) studio.steerTurn(thread.threadId, turn, value.text)
            else studio.sendTurn(thread.threadId, value.text, settings)
        if (queued) value = TextFieldValue()
    }

    Column(Modifier.fillMaxWidth().padding(start = 12.dp, end = 12.dp, bottom = 6.dp)) {
        OutlinedTextField(value, { value = it }, Modifier.fillMaxWidth().onPreviewKeyEvent { event ->
            val enter = event.key == Key.Enter || event.key == Key.NumPadEnter
            if (enter && canSubmit && ComposerRules.submitOnEnter(
                    event.type == KeyEventType.KeyDown, event.nativeKeyEvent.repeatCount,
                    event.isShiftPressed || event.isCtrlPressed || event.isAltPressed || event.isMetaPressed,
                    composing = value.composition != null,
                    softKeyboard = (event.nativeKeyEvent.flags and android.view.KeyEvent.FLAG_SOFT_KEYBOARD) != 0,
                )) {
                submit()
                true
            } else false
        }, placeholder = { Text(if (running) "Steer this turn…" else "Message ${thread.provider.label}…") },
            maxLines = 4, shape = MaterialTheme.shapes.large)
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End, verticalAlignment = Alignment.CenterVertically) {
            if (running) TextButton(enabled = online && capability?.supportsInterrupt == true && thread.status != "stopping",
                onClick = { studio.interruptTurn(thread.threadId, turn) }) { Text("Stop", color = MaterialTheme.colorScheme.error) }
            TextButton(enabled = canSubmit, onClick = ::submit) { Text(if (running) "Steer" else "Send") }
        }
    }
}
