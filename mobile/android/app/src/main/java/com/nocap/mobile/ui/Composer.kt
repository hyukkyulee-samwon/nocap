package com.nocap.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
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
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.key.*
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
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
 * The provider's own composer: a floating pill for Codex, a warm card with a
 * terracotta send button for Claude, a blue-bordered card for Antigravity. It
 * holds the draft, the provider controls and the send/stop button. [settings]
 * is what the chips show; [turnSettings] is sent with the turn when the
 * provider cannot change settings live.
 */
@Composable
internal fun Composer(
    thread: HarnessThreadSummary, capability: ProviderCapabilities?, allowWrite: Boolean, canWrite: Boolean,
    settings: ProviderSettings, turnSettings: ProviderSettings?, rateLimit: LiveRateLimit?,
    onSettings: (ProviderSettings) -> Unit, studio: NocapViewModel, skin: ProviderChatSkin,
    draftState: MutableState<TextFieldValue>, onLocalCommand: (ChatCommand) -> Boolean,
) {
    if (!allowWrite) {
        ReadOnlyBar()
        return
    }
    var value by draftState
    var manualPalette by rememberSaveable(thread.threadId) { mutableStateOf<Boolean?>(null) }
    val focus = remember { FocusRequester() }
    val turn = thread.activeTurnId
    val canSteer = ComposerRules.canSteer(thread.provider, thread.status, turn, capability?.supportsSteer == true)
    val idle = turn == null && thread.status in setOf("idle", "error")
    val usable = canWrite && capability?.available == true
    val action = remember(value.text) { SlashCommandRules.dispatch(value.text) }
    fun canSubmit(current: ChatCommand = action) = when (current) {
        ChatCommand.Diff, ChatCommand.Clear -> true
        ChatCommand.Fork, is ChatCommand.SideChat -> usable
        ChatCommand.Send -> usable && (idle || canSteer) && ComposerRules.canSubmit(value.text)
    }
    val owner = "composer:${thread.threadId}"
    val command = studio.commandFor(owner)
    // The text on its way to the Mac. The field is cleared as it leaves, and gets it back if the send does not go through.
    var pendingDraft by rememberSaveable(thread.threadId) { mutableStateOf<String?>(null) }
    LaunchedEffect(command) {
        val draft = pendingDraft
        fun restore() {
            if (draft == null) return
            // Anything typed while waiting is kept, below what failed to send.
            val text = if (value.text.isBlank()) draft else draft + "\n" + value.text
            value = TextFieldValue(text, TextRange(text.length))
        }
        if (command == null) {
            // Forgotten before any answer came, by a disconnect or an app restart.
            pendingDraft = null
            restore()
            return@LaunchedEffect
        }
        val ack = command.ack ?: return@LaunchedEffect
        pendingDraft = null
        if (!ack.ok) restore() else {
            val sent = when (val message = command.message) {
                is WsClientMsg.SendTurn -> message.prompt
                is WsClientMsg.SteerTurn -> message.prompt
                else -> null
            }
            // A send that timed out had its text put back; a late ack means it was delivered after all.
            if (draft == null && SlashCommandRules.promptForSend(value.text) == sent) value = TextFieldValue()
            studio.consumeCommand(owner, command.id)
        }
    }

    fun submit() {
        val draft = value.text
        val current = SlashCommandRules.dispatch(draft)
        if (!canSubmit(current)) return
        if (current != ChatCommand.Send) {
            if (onLocalCommand(current)) {
                value = TextFieldValue()
                manualPalette = null
            }
            return
        }
        val text = SlashCommandRules.promptForSend(draft)
        val queued = if (canSteer && turn != null) studio.steerTurn(thread.threadId, turn, text)
            else studio.sendTurn(thread.threadId, text, turnSettings)
        if (queued) {
            // Clears even mid-composition: the composing syllable was part of what was sent.
            pendingDraft = draft
            value = TextFieldValue()
        }
    }

    val provider = thread.provider
    val interactions = remember { MutableInteractionSource() }
    val focused by interactions.collectIsFocusedAsState()
    val typedPrefix = (value.text.startsWith('/') || (provider == Provider.Codex && value.text.startsWith('$'))) &&
        value.text.none(Char::isWhitespace)
    val palette = manualPalette ?: typedPrefix
    val filter = if (typedPrefix) value.text else "/"
    val suggestions = remember(filter, provider, capability?.slashCommands) {
        SlashCommandRules.suggestions(filter, provider, capability?.slashCommands.orEmpty())
    }
    Column(Modifier.fillMaxWidth().padding(start = 12.dp, end = 12.dp, top = 2.dp, bottom = 8.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (palette && suggestions.isEmpty()) {
            Text(stringResource(R.string.slash_empty), Modifier.padding(horizontal = 8.dp), color = skin.inkMuted,
                style = MaterialTheme.typography.labelSmall)
        } else if (palette) {
            Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                for (suggestion in suggestions) {
                    Surface(onClick = {
                        val tail = if (typedPrefix) "" else value.text
                        value = TextFieldValue("$suggestion $tail", TextRange(suggestion.length + 1))
                        manualPalette = null
                        focus.requestFocus()
                    }, shape = skin.chipShape,
                        color = skin.chip, contentColor = skin.ink, border = BorderStroke(1.dp, skin.chipBorder)) {
                        Column(Modifier.padding(horizontal = 12.dp, vertical = 6.dp)) {
                            Text(suggestion, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.labelLarge)
                            val description = SlashCommandRules.description(suggestion)
                            Text(if (description != null) stringResource(description) else stringResource(R.string.slash_provider, provider.label),
                                color = skin.inkMuted, style = MaterialTheme.typography.labelSmall)
                        }
                    }
                }
            }
        }
        Surface(shape = skin.composerShape, color = skin.composer, contentColor = skin.ink, shadowElevation = skin.composerElevation,
            border = BorderStroke(1.dp, if (focused) skin.composerFocusedBorder else skin.composerBorder)) {
            Column {
                val textStyle = skin.prose.copy(color = skin.ink)
                BasicTextField(value, { value = it; manualPalette = null },
                    Modifier.fillMaxWidth().focusRequester(focus).padding(start = 18.dp, end = 18.dp, top = 14.dp, bottom = 5.dp).onPreviewKeyEvent { event ->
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
                    cursorBrush = SolidColor(skin.accent),
                    decorationBox = { field ->
                        Box {
                            if (value.text.isEmpty()) {
                                Text(if (canSteer) stringResource(R.string.composer_steer_hint)
                                    else stringResource(R.string.composer_hint, provider.label),
                                    style = textStyle, color = skin.inkMuted, maxLines = 1)
                            }
                            field()
                        }
                    })
                Row(Modifier.fillMaxWidth().padding(start = 8.dp, end = 8.dp, bottom = 6.dp), verticalAlignment = Alignment.Bottom) {
                    val paletteLabel = stringResource(R.string.slash_palette)
                    IconButton(onClick = {
                        if (!palette && value.text.isEmpty()) {
                            value = TextFieldValue("/", TextRange(1))
                            focus.requestFocus()
                        }
                        manualPalette = !palette
                    }, modifier = Modifier.size(40.dp).semantics { contentDescription = paletteLabel }) {
                        Text(stringResource(R.string.slash_symbol), color = skin.accentInk, fontFamily = FontFamily.Monospace)
                    }
                    Column(Modifier.weight(1f)) {
                        // Settings stay editable during a turn; they just take effect on the next one.
                        if (!idle) Text(stringResource(R.string.applies_next_turn), Modifier.padding(start = 6.dp),
                            style = MaterialTheme.typography.labelSmall, color = skin.inkMuted)
                        SettingsRibbon(settings, capability, usable, rateLimit, appliesNextTurn = !idle, skin = skin,
                            runningModel = thread.model, onChange = onSettings)
                    }
                    Spacer(Modifier.width(6.dp))
                    Row(Modifier.padding(bottom = 2.dp), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        // During a turn the send button gives way to Stop, and returns beside it once there is a steer to send.
                        // A steer on its way keeps the button, and its spinner, though the field is already empty.
                        val sending = idle || action != ChatCommand.Send || (canSteer && (value.text.isNotBlank() || pendingDraft != null))
                        if (!idle && turn != null) {
                            ComposerButton(skin, Icons.Default.Stop, stringResource(R.string.stop), quiet = sending,
                                enabled = canWrite && capability?.supportsInterrupt == true && thread.status != "stopping") {
                                studio.interruptTurn(thread.threadId, turn)
                            }
                        }
                        if (sending) {
                            ComposerButton(skin, Icons.Default.ArrowUpward, stringResource(if (canSteer) R.string.steer else R.string.send),
                                quiet = false, enabled = canSubmit(), busy = studio.commandPending && pendingDraft != null, onClick = ::submit)
                        }
                    }
                }
            }
        }
    }
}

/**
 * The 40dp send or stop button in the skin's shape and colours: a black disc
 * for Codex, a terracotta rounded square for Claude, a Google Blue disc for
 * Antigravity. [quiet] is the secondary look Stop takes when Send sits beside it.
 */
@Composable
private fun ComposerButton(
    skin: ProviderChatSkin, icon: ImageVector, label: String, quiet: Boolean, enabled: Boolean, busy: Boolean = false,
    onClick: () -> Unit,
) {
    val container = if (quiet) skin.chip else skin.send
    Surface(onClick = onClick, enabled = enabled, modifier = Modifier.size(40.dp), shape = skin.sendShape,
        color = if (enabled || busy) container else container.copy(alpha = .35f), contentColor = if (quiet) skin.ink else skin.onSend,
        border = if (quiet) BorderStroke(1.dp, skin.chipBorder) else null) {
        Box(contentAlignment = Alignment.Center) {
            // The field is already empty, so the spinner is what says the message is on its way.
            if (busy) CircularProgressIndicator(Modifier.size(18.dp).semantics { contentDescription = label }, strokeWidth = 2.dp,
                color = LocalContentColor.current)
            else Icon(icon, label, Modifier.size(20.dp))
        }
    }
}
