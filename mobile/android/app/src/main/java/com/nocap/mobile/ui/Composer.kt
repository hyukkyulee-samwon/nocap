package com.nocap.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowUpward
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.input.key.*
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp
import com.nocap.mobile.R
import com.nocap.mobile.core.*

/** Shown in place of the composer when the pairing has no chat permission. */
@Composable
internal fun ReadOnlyBar(modifier: Modifier = Modifier) {
    Surface(modifier.fillMaxWidth().padding(start = 12.dp, end = 12.dp, bottom = 8.dp), shape = MaterialTheme.shapes.large,
        color = MaterialTheme.colorScheme.surfaceContainerHigh, border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant)) {
        Row(Modifier.padding(horizontal = 14.dp, vertical = 13.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Icon(Icons.Default.Lock, null, Modifier.size(18.dp), tint = amber())
            Text(stringResource(R.string.read_only_notice), style = MaterialTheme.typography.bodyMedium)
        }
    }
}

/**
 * One rounded container holding the draft, the provider controls and the
 * send/stop button. [settings] is what the chips show; [turnSettings] is sent
 * with the turn when the provider cannot change settings live.
 */
@Composable
internal fun Composer(
    thread: HarnessThreadSummary, capability: ProviderCapabilities?, allowWrite: Boolean, canWrite: Boolean,
    settings: ProviderSettings, turnSettings: ProviderSettings?, rateLimit: LiveRateLimit?,
    onSettings: (ProviderSettings) -> Unit, studio: NocapViewModel,
) {
    if (!allowWrite) {
        ReadOnlyBar()
        return
    }
    var value by rememberSaveable(thread.threadId, stateSaver = TextFieldValue.Saver) { mutableStateOf(TextFieldValue()) }
    val turn = thread.activeTurnId
    val canSteer = ComposerRules.canSteer(thread.provider, thread.status, turn, capability?.supportsSteer == true)
    val idle = turn == null && thread.status in setOf("idle", "error")
    val usable = canWrite && capability?.available == true
    fun canSubmit() = usable && (idle || canSteer) && ComposerRules.canSubmit(value.text)
    val owner = "composer:${thread.threadId}"
    val command = studio.commandFor(owner)
    LaunchedEffect(command) {
        if (command?.ack?.ok == true) {
            val sent = when (val message = command.message) {
                is WsClientMsg.SendTurn -> message.prompt
                is WsClientMsg.SteerTurn -> message.prompt
                else -> null
            }
            // Clears even mid-composition: the composing syllable was part of what was sent.
            if (value.text == sent) value = TextFieldValue()
            studio.consumeCommand(owner, command.id)
        }
    }

    fun submit() {
        if (!canSubmit()) return
        if (canSteer && turn != null) studio.steerTurn(thread.threadId, turn, value.text)
        else studio.sendTurn(thread.threadId, value.text, turnSettings)
    }

    val provider = thread.provider
    val interactions = remember { MutableInteractionSource() }
    val focused by interactions.collectIsFocusedAsState()
    val suggestions = remember(value.text, capability?.slashCommands) {
        ComposerRules.slashSuggestions(value.text, capability?.slashCommands.orEmpty())
    }
    Column(Modifier.fillMaxWidth().padding(start = 12.dp, end = 12.dp, bottom = 8.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (suggestions.isNotEmpty()) {
            Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                for (suggestion in suggestions) {
                    Surface(onClick = { value = TextFieldValue("$suggestion ", TextRange(suggestion.length + 1)) }, shape = CircleShape,
                        color = MaterialTheme.colorScheme.surfaceContainerHigh, border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant)) {
                        Text(suggestion, Modifier.padding(horizontal = 12.dp, vertical = 7.dp), fontFamily = FontFamily.Monospace,
                            style = MaterialTheme.typography.labelLarge)
                    }
                }
            }
        }
        Surface(shape = RoundedCornerShape(if (provider == Provider.Codex) 24.dp else 18.dp), color = provider.composerSurface(),
            contentColor = MaterialTheme.colorScheme.onSurface,
            border = BorderStroke(1.dp, if (focused) provider.brand.copy(alpha = .7f) else MaterialTheme.colorScheme.outlineVariant)) {
            Column {
                val textStyle = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onSurface)
                BasicTextField(value, { value = it },
                    Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, top = 13.dp, bottom = 5.dp).onPreviewKeyEvent { event ->
                        val enter = event.key == Key.Enter || event.key == Key.NumPadEnter
                        if (enter && canSubmit() && ComposerRules.submitOnEnter(
                                event.type == KeyEventType.KeyDown, event.nativeKeyEvent.repeatCount,
                                event.isShiftPressed || event.isCtrlPressed || event.isAltPressed || event.isMetaPressed,
                                composing = value.composition != null,
                                softKeyboard = (event.nativeKeyEvent.flags and android.view.KeyEvent.FLAG_SOFT_KEYBOARD) != 0,
                            )) {
                            submit()
                            true
                        } else false
                    },
                    textStyle = textStyle, maxLines = 6, interactionSource = interactions,
                    keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
                    cursorBrush = SolidColor(provider.accent()),
                    decorationBox = { field ->
                        Box {
                            if (value.text.isEmpty()) {
                                Text(if (canSteer) stringResource(R.string.composer_steer_hint)
                                    else stringResource(R.string.composer_hint, provider.label),
                                    style = textStyle, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
                            }
                            field()
                        }
                    })
                Row(Modifier.fillMaxWidth().padding(start = 8.dp, end = 8.dp, bottom = 6.dp), verticalAlignment = Alignment.Bottom) {
                    Column(Modifier.weight(1f)) {
                        // Settings stay editable during a turn; they just take effect on the next one.
                        if (!idle) Text(stringResource(R.string.applies_next_turn), Modifier.padding(start = 6.dp),
                            style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        SettingsRibbon(settings, capability, usable, rateLimit, appliesNextTurn = !idle, onChange = onSettings)
                    }
                    Spacer(Modifier.width(6.dp))
                    Row(Modifier.padding(bottom = 4.dp), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        if (!idle && turn != null) {
                            FilledIconButton(onClick = { studio.interruptTurn(thread.threadId, turn) },
                                enabled = canWrite && capability?.supportsInterrupt == true && thread.status != "stopping",
                                modifier = Modifier.size(40.dp), colors = IconButtonDefaults.filledIconButtonColors(
                                    containerColor = MaterialTheme.colorScheme.onSurface, contentColor = MaterialTheme.colorScheme.surface)) {
                                Icon(Icons.Default.Stop, stringResource(R.string.stop), Modifier.size(20.dp))
                            }
                        }
                        if (idle || canSteer) {
                            FilledIconButton(onClick = ::submit, enabled = canSubmit(), modifier = Modifier.size(40.dp),
                                colors = IconButtonDefaults.filledIconButtonColors(containerColor = provider.brand, contentColor = Color.White)) {
                                Icon(Icons.Default.ArrowUpward, stringResource(if (canSteer) R.string.steer else R.string.send), Modifier.size(20.dp))
                            }
                        }
                    }
                }
            }
        }
    }
}

// Claude Code's composer is a warm paper tone on the Mac; the others use the plain surface.
@Composable
private fun Provider.composerSurface(): Color = when (this) {
    Provider.Claude -> if (isSystemInDarkTheme()) Color(0xFF292522) else Color(0xFFFCF8F4)
    else -> MaterialTheme.colorScheme.surface
}
