package com.nocap.mobile.ui

import android.Manifest
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.media.MediaRecorder
import android.os.Build
import android.os.SystemClock
import android.widget.Toast
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.core.LinearOutSlowInEasing
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowUpward
import androidx.compose.material.icons.filled.AttachFile
import androidx.compose.material.icons.filled.AudioFile
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.CloseFullscreen
import androidx.compose.material.icons.filled.ErrorOutline
import androidx.compose.material.icons.filled.FolderOpen
import androidx.compose.material.icons.filled.InsertDriveFile
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.Mic
import androidx.compose.material.icons.filled.OpenInFull
import androidx.compose.material.icons.filled.PhotoLibrary
import androidx.compose.material.icons.filled.PictureAsPdf
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material.icons.filled.Tune
import androidx.compose.material.icons.filled.Videocam
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.key.*
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import java.io.File
import java.util.Locale
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext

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
 * provider cannot change settings live. With [imeVisible] on a phone, the
 * settings fold into one bar so the draft sits right above the keyboard.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun Composer(
    thread: HarnessThreadSummary, capability: ProviderCapabilities?, allowWrite: Boolean, canWrite: Boolean,
    allowApprovals: Boolean, settings: ProviderSettings, turnSettings: ProviderSettings?, rateLimit: LiveRateLimit?,
    onSendTurn: (String, ProviderSettings?, List<AttachmentRef>) -> Boolean, onSettings: (ProviderSettings) -> Unit, studio: NocapViewModel, skin: ProviderChatSkin,
    draftState: MutableState<TextFieldValue>, voice: VoiceController, voiceInputPaused: Boolean,
    onSteerQueued: (String) -> Unit, onLocalCommand: (ChatCommand) -> Boolean, imeVisible: Boolean = false,
) {
    if (!allowWrite) {
        ReadOnlyBar()
        return
    }
    val context = LocalContext.current
    var value by draftState
    var manualPalette by rememberSaveable(thread.threadId) { mutableStateOf<Boolean?>(null) }
    // What a palette opened from a button lists: every command for "/", skills first for "$".
    var manualTrigger by rememberSaveable(thread.threadId) { mutableStateOf("/") }
    var showAttachSheet by rememberSaveable(thread.threadId) { mutableStateOf(false) }

    // Audio memo recording state (distinct from speech dictation VoiceController!).
    var activeRecorder by remember(thread.threadId) { mutableStateOf<MediaRecorder?>(null) }
    var recordingFile by remember(thread.threadId) { mutableStateOf<File?>(null) }
    var recordingStartedMs by remember(thread.threadId) { mutableLongStateOf(0L) }
    var recordingElapsedSec by remember(thread.threadId) { mutableIntStateOf(0) }
    val recordingMemo = activeRecorder != null

    fun releaseRecorder(deleteFile: Boolean) {
        val recorder = activeRecorder
        val file = recordingFile
        activeRecorder = null
        recordingFile = null
        recordingStartedMs = 0L
        recordingElapsedSec = 0
        if (recorder != null) {
            runCatching { recorder.stop() }
            runCatching { recorder.release() }
        }
        if (deleteFile && file != null) {
            runCatching { file.delete() }
        }
    }

    fun startAudioMemoRecording() {
        if (activeRecorder != null) return
        voice.cancelListening()
        val outputFile = File(studio.attachmentsDir(), "staged-${UUID.randomUUID()}.m4a")
        val recorder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            MediaRecorder(context)
        } else {
            @Suppress("DEPRECATION") MediaRecorder()
        }
        val started = runCatching {
            recorder.setAudioSource(MediaRecorder.AudioSource.MIC)
            recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4)
            recorder.setAudioEncoder(MediaRecorder.AudioEncoder.AAC)
            recorder.setAudioEncodingBitRate(96_000)
            recorder.setAudioSamplingRate(44_100)
            recorder.setOutputFile(outputFile.absolutePath)
            recorder.prepare()
            recorder.start()
        }.isSuccess
        if (!started) {
            runCatching { recorder.release() }
            runCatching { outputFile.delete() }
            Toast.makeText(context, context.getString(R.string.attachment_error_record), Toast.LENGTH_SHORT).show()
            return
        }
        recordingFile = outputFile
        recordingStartedMs = SystemClock.elapsedRealtime()
        recordingElapsedSec = 0
        activeRecorder = recorder
    }

    fun stopAndAttachAudioMemo() {
        val recorder = activeRecorder ?: return
        val file = recordingFile
        activeRecorder = null
        recordingFile = null
        recordingStartedMs = 0L
        recordingElapsedSec = 0
        val stopped = runCatching { recorder.stop() }.isSuccess
        runCatching { recorder.release() }
        if (stopped && file != null && file.isFile && file.length() > 0L) {
            val name = "voice-memo-${System.currentTimeMillis() / 1000L}.m4a"
            studio.stageAndUploadFile(thread.threadId, file, name, "audio/mp4")
        } else {
            if (file != null) runCatching { file.delete() }
            Toast.makeText(context, context.getString(R.string.attachment_error_record), Toast.LENGTH_SHORT).show()
        }
    }

    LaunchedEffect(recordingMemo) {
        while (recordingMemo) {
            recordingElapsedSec = ((SystemClock.elapsedRealtime() - recordingStartedMs) / 1000L).toInt().coerceAtLeast(0)
            delay(500)
        }
    }
    DisposableEffect(thread.threadId) {
        onDispose { releaseRecorder(deleteFile = true) }
    }

    val mediaPicker = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(8)) { uris ->
        for (uri in uris) studio.stageAndUploadUri(thread.threadId, uri)
    }
    val docPicker = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        for (uri in uris) studio.stageAndUploadUri(thread.threadId, uri)
    }
    val recordPermLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) startAudioMemoRecording()
        else Toast.makeText(context, context.getString(R.string.attachment_permission_denied), Toast.LENGTH_SHORT).show()
    }

    val pendingAttachments = studio.attachmentsFor(thread.threadId)
    val readyAttachments = remember(pendingAttachments) { pendingAttachments.filter { it.isReady } }
    val hasUploading = remember(pendingAttachments) { pendingAttachments.any { it.uploading } }

    val focus = remember { FocusRequester() }
    val turn = thread.activeTurnId
    val canSteer = ComposerRules.canSteer(thread.provider, thread.status, turn, capability?.supportsSteer == true)
    val idle = turn == null && thread.status in setOf("idle", "error")
    val usable = canWrite && capability?.available == true
    val canAttach = usable && idle && !recordingMemo
    val canDictate = usable && (idle || canSteer) && !voiceInputPaused && !recordingMemo
    val provider = thread.provider
    val action = remember(value.text, provider) { ComposerRules.dispatch(value.text, provider) }
    val owner = "composer:${thread.threadId}"
    val command = studio.commandFor(owner)
    // Whether the last message arrived is still being worked out. Its text may yet come back to the field.
    val settlingLastSend = command?.awaitingSnapshot == true
    fun canSubmitFor(text: String, current: ChatCommand = ComposerRules.dispatch(text, provider)) = when (current) {
        // Another provider's side command is explained above the field, never sent.
        is ChatCommand.Hint -> false
        ChatCommand.Diff, ChatCommand.Clear -> true
        ChatCommand.Fork, is ChatCommand.SideChat -> usable
        is ChatCommand.Plan -> usable && (current.prompt.isBlank() || idle)
        ChatCommand.Send -> usable && !settlingLastSend && when {
            canSteer -> !hasUploading && ComposerRules.canSubmit(text)
            idle -> ComposerRules.canSubmit(text, hasReadyAttachments = readyAttachments.isNotEmpty(), hasUploading = hasUploading)
            else -> false
        }
    }
    // The text on its way to the Mac. The field is cleared as it leaves, and gets it back if the send does not go through.
    // Its attachments wait in the view model, which outlives this composition.
    var pendingDraft by rememberSaveable(thread.threadId) { mutableStateOf<String?>(null) }
    LaunchedEffect(command) {
        if (command != null && (command.ack == null || command.awaitingSnapshot)) return@LaunchedEffect
        val draft = pendingDraft
        val sentAtts = studio.takeSentAttachments(thread.threadId)
        pendingDraft = null
        fun restore() {
            if (draft != null && draft.isNotEmpty()) {
                // Anything typed while waiting is kept, below what failed to send.
                val text = if (value.text.isBlank()) draft else draft + "\n" + value.text
                value = TextFieldValue(text, TextRange(text.length))
            }
            if (sentAtts.isNotEmpty()) {
                studio.restorePendingAttachments(thread.threadId, sentAtts)
            }
        }
        if (command == null) {
            // Forgotten before any answer came, by a disconnect or an app restart.
            restore()
            return@LaunchedEffect
        }
        if (command.ack?.ok != true) restore() else {
            val message = command.message
            val sent = when (message) {
                is WsClientMsg.SendTurn -> message.prompt
                is WsClientMsg.SteerTurn -> message.prompt
                else -> null
            }
            // A send that timed out had its draft put back; a late ack means it was delivered after all.
            if (draft == null && ComposerRules.promptForSend(value.text) == sent) {
                value = TextFieldValue()
                if (message is WsClientMsg.SendTurn) studio.dropDeliveredAttachments(thread.threadId, message.attachments)
            }
            studio.consumeCommand(owner, command.id)
        }
    }

    fun submit(overrideDraft: String? = null) {
        val draft = overrideDraft ?: value.text
        val current = ComposerRules.dispatch(draft, provider)
        if (!canSubmitFor(draft, current)) return
        if (current != ChatCommand.Send) {
            if (onLocalCommand(current)) {
                value = TextFieldValue()
                manualPalette = null
            }
            return
        }
        val text = ComposerRules.promptForSend(draft)
        val sendingAttachments = if (canSteer && turn != null) emptyList() else readyAttachments
        val queued = if (canSteer && turn != null) studio.steerTurn(thread.threadId, turn, text)
            else onSendTurn(text, turnSettings, sendingAttachments.mapNotNull { it.toRef() })
        if (queued) {
            if (canSteer && turn != null) onSteerQueued(turn)
            // Clears even mid-composition: the composing syllable was part of what was sent.
            pendingDraft = draft
            studio.holdSentAttachments(thread.threadId, sendingAttachments)
            if (sendingAttachments.isNotEmpty()) {
                studio.clearPendingAttachments(thread.threadId)
            }
            value = TextFieldValue()
        }
    }

    // A recognition result can outlive several recompositions (including a change of turn or write access).
    val finishDictation by rememberUpdatedState<(String?, String, Boolean) -> Unit> { startedTurn, spoken, isFinal ->
        val text = VoiceText.mergeTranscript(value.text, spoken)
        value = TextFieldValue(text, TextRange(text.length))
        // Keep partial text or a draft whose turn changed for review, rather than sending it automatically.
        if (isFinal && studio.voiceAutoSend && canDictate && !studio.commandPending && startedTurn == turn &&
            ComposerRules.dispatch(text, provider) == ChatCommand.Send) submit(text)
    }
    DisposableEffect(voice) { onDispose { voice.cancelListening() } }
    val dictating = voice.inputActive
    // Dictation is only ever previewed here. The draft itself is written once, when it ends and the field
    // is read-only, so a Hangul syllable still being composed is never rewritten under the keyboard.
    val fieldValue = if (voice.isListening && voice.partialText.isNotEmpty()) {
        val preview = VoiceText.mergeTranscript(value.text, voice.partialText)
        TextFieldValue(preview, TextRange(preview.length))
    } else value
    val effectiveText = fieldValue.text
    val effectiveAction = remember(effectiveText, provider) { ComposerRules.dispatch(effectiveText, provider) }
    val submitEnabled = canSubmitFor(effectiveText, effectiveAction)
    fun submitDisplayedText() {
        if (voice.inputActive) {
            val textNow = if (voice.partialText.isNotEmpty()) {
                VoiceText.mergeTranscript(value.text, voice.partialText)
            } else {
                value.text
            }
            if (!canSubmitFor(textNow)) return
            // Invalidate the session before submitting so a late result cannot append or send again.
            voice.cancelListening()
            value = TextFieldValue(textNow, TextRange(textNow.length))
            submit(textNow)
            return
        }
        submit()
    }
    val keyboard = LocalSoftwareKeyboardController.current
    LaunchedEffect(voice.isListening) {
        // The field is read-only while dictating, so the keyboard would only cover the transcript.
        if (voice.isListening) keyboard?.hide()
    }

    val interactions = remember { MutableInteractionSource() }
    val focused by interactions.collectIsFocusedAsState()
    val typedPrefix = (value.text.startsWith('/') || (provider == Provider.Codex && value.text.startsWith('$'))) &&
        value.text.none(Char::isWhitespace)
    val palette = manualPalette ?: typedPrefix
    val filter = when {
        manualPalette == true -> manualTrigger
        typedPrefix -> value.text
        else -> "/"
    }
    val suggestions = if (palette) {
        val catalog = remember(provider, capability?.slashCommandEntries, capability?.slashCommands) {
            ComposerRules.catalog(provider, capability?.slashCommandEntries.orEmpty(), capability?.slashCommands.orEmpty())
        }
        remember(filter, provider, catalog) { ComposerRules.matching(filter, provider, catalog) }
    } else emptyList()
    // The '/' and '$' buttons: each opens the palette on its own trigger, and closes it when it is already showing that list.
    fun togglePalette(trigger: String) {
        val open = palette && filter.startsWith(trigger)
        if (!open && (value.text.isEmpty() || value.text == "/" || value.text == "$")) {
            value = TextFieldValue(trigger, TextRange(1))
            focus.requestFocus()
        }
        // A command already half typed keeps filtering the list it belongs to.
        manualTrigger = if (typedPrefix && value.text.startsWith(trigger)) value.text else trigger
        manualPalette = !open
    }
    Column(Modifier.fillMaxWidth().padding(start = 12.dp, end = 12.dp, top = 2.dp, bottom = 8.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (!dictating && action is ChatCommand.Hint) {
            Text(stringResource(action.message, provider.label), Modifier.padding(horizontal = 8.dp), color = skin.accentInk,
                style = MaterialTheme.typography.labelMedium)
        } else if (!dictating && palette && suggestions.isEmpty()) {
            Text(stringResource(R.string.slash_empty), Modifier.padding(horizontal = 8.dp), color = skin.inkMuted,
                style = MaterialTheme.typography.labelSmall)
        } else if (!dictating && palette) {
            Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                for (suggestion in suggestions) {
                    val command = suggestion.command
                    Surface(onClick = {
                        val tail = if (typedPrefix) "" else value.text
                        value = TextFieldValue("$command $tail", TextRange(command.length + 1))
                        manualPalette = null
                        focus.requestFocus()
                    }, shape = skin.chipShape,
                        color = skin.chip, contentColor = skin.ink, border = BorderStroke(1.dp, skin.chipBorder)) {
                        // A skill's description can run to a sentence or two; the chip shows where it starts.
                        Column(Modifier.widthIn(max = 260.dp).padding(horizontal = 12.dp, vertical = 6.dp)) {
                            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                Text(command, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.labelLarge, maxLines = 1)
                                suggestion.argumentHint?.let {
                                    Text(it, color = skin.inkMuted, fontFamily = FontFamily.Monospace,
                                        style = MaterialTheme.typography.labelLarge, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                }
                            }
                            val ownWording = suggestion.descriptionRes
                            Text(suggestion.description ?: if (ownWording != null) stringResource(ownWording)
                                else stringResource(R.string.slash_provider, provider.label),
                                color = skin.inkMuted, style = MaterialTheme.typography.labelSmall, maxLines = 1,
                                overflow = TextOverflow.Ellipsis)
                        }
                    }
                }
            }
        }
        Surface(shape = skin.composerShape, color = skin.composer, contentColor = skin.ink,
            shadowElevation = if (focused) 4.dp else skin.composerElevation,
            border = BorderStroke(if (focused) 1.5.dp else 1.dp, if (focused) skin.accent else skin.composerBorder)) {
            Column {
                if (dictating) Box(Modifier.padding(start = 16.dp, top = 8.dp)) {
                    Pill(stringResource(if (studio.voiceAutoSend) R.string.voice_auto_badge else R.string.voice_review_badge),
                        if (studio.voiceAutoSend) amber() else skin.accentInk)
                }
                if (voice.isListening) {
                    Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 6.dp),
                        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        LiveVoiceWaveform(voice, skin.accent)
                        val languageLabel = stringResource(R.string.voice_lang_switch)
                        Surface(onClick = voice::cycleLanguage, modifier = Modifier.semantics { contentDescription = languageLabel },
                            shape = CircleShape, color = skin.chip, contentColor = skin.ink, border = BorderStroke(1.dp, skin.chipBorder)) {
                            Text(stringResource(when (voice.language) {
                                VoiceLanguage.Auto -> R.string.voice_lang_auto
                                VoiceLanguage.Korean -> R.string.voice_lang_ko
                                VoiceLanguage.English -> R.string.voice_lang_en
                            }), Modifier.padding(horizontal = 10.dp, vertical = 5.dp), style = MaterialTheme.typography.labelMedium, maxLines = 1)
                        }
                        Spacer(Modifier.weight(1f))
                        TextButton(onClick = voice::cancelListening, contentPadding = PaddingValues(horizontal = 8.dp)) {
                            Icon(Icons.Default.Close, contentDescription = null, modifier = Modifier.size(16.dp))
                            Spacer(Modifier.width(4.dp))
                            Text(stringResource(R.string.cancel))
                        }
                        TextButton(onClick = {
                            if (studio.voiceAutoSend) voice.stopListening() else voice.commitNow()
                        }, contentPadding = PaddingValues(horizontal = 8.dp)) {
                            Icon(Icons.Default.Check, contentDescription = null, modifier = Modifier.size(16.dp))
                            Spacer(Modifier.width(4.dp))
                            Text(stringResource(R.string.voice_done))
                        }
                    }
                    // Dictation carries on across pauses, so say how it ends until the first words appear.
                    if (voice.partialText.isEmpty()) Text(stringResource(R.string.voice_tap_done), Modifier.padding(horizontal = 16.dp),
                        color = skin.inkMuted, style = MaterialTheme.typography.labelMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                if (recordingMemo) {
                    AudioMemoRecorderBar(
                        elapsedSec = recordingElapsedSec,
                        skin = skin,
                        onCancel = { releaseRecorder(deleteFile = true) },
                        onStopAndAttach = ::stopAndAttachAudioMemo,
                    )
                }
                if (pendingAttachments.isNotEmpty()) {
                    AttachmentPreviewStrip(
                        attachments = pendingAttachments,
                        skin = skin,
                        onRemove = { studio.removePendingAttachment(thread.threadId, it) },
                    )
                }
                val textStyle = skin.prose.copy(color = skin.ink, fontSize = 15.5.sp, lineHeight = 23.sp)
                var expandedInput by rememberSaveable(thread.threadId) { mutableStateOf(false) }
                var lineCount by remember { mutableIntStateOf(1) }
                // The toggle only earns its place once the draft outgrows the compact field.
                val collapsedLines = if (imeVisible) 5 else 6
                val canExpand = lineCount > collapsedLines || expandedInput
                // A well of its own, set off from both the composer card and the transcript behind it.
                val wellShape = RoundedCornerShape(12.dp)
                Row(Modifier.fillMaxWidth().padding(horizontal = 10.dp, vertical = 8.dp).clip(wellShape)
                    .background(if (skin.dark) Color(0xFF171715) else Color(0xFFF6F5F0))
                    .border(1.dp, skin.composerBorder.copy(alpha = .55f), wellShape)
                    // The margin around the text opens the keyboard too.
                    .pointerInput(dictating) {
                        if (!dictating) detectTapGestures {
                            focus.requestFocus()
                            keyboard?.show()
                        }
                    }
                    .padding(start = 12.dp, end = if (canExpand) 4.dp else 12.dp, top = 10.dp, bottom = 10.dp)) {
                    BasicTextField(fieldValue, {
                        // Read-only fields can still emit selection changes; don't save the live preview as the draft.
                        if (!voice.inputActive) {
                            value = it
                            manualPalette = null
                        }
                    },
                        Modifier.weight(1f).heightIn(min = 44.dp).focusRequester(focus).onPreviewKeyEvent { event ->
                            val enter = event.key == Key.Enter || event.key == Key.NumPadEnter
                            if (enter && submitEnabled && ComposerRules.submitOnEnter(
                                    event.type == KeyEventType.KeyDown, event.nativeKeyEvent.repeatCount,
                                    event.isShiftPressed || event.isCtrlPressed || event.isAltPressed || event.isMetaPressed,
                                    composing = !dictating && fieldValue.composition != null,
                                    softKeyboard = (event.nativeKeyEvent.flags and android.view.KeyEvent.FLAG_SOFT_KEYBOARD) != 0,
                                )) {
                                submitDisplayedText()
                                true
                            } else false
                        },
                        readOnly = dictating, textStyle = textStyle,
                        // Past the limit the field scrolls, with the caret kept in view.
                        maxLines = if (expandedInput) 12 else collapsedLines,
                        interactionSource = interactions,
                        keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
                        onTextLayout = {
                            lineCount = it.lineCount
                            // A draft that got short again, or was sent, goes back to the compact field.
                            if (it.lineCount <= collapsedLines) expandedInput = false
                        },
                        cursorBrush = SolidColor(skin.accent),
                        decorationBox = { field ->
                            Box(contentAlignment = Alignment.CenterStart) {
                                if (fieldValue.text.isEmpty()) {
                                    Text(if (canSteer) stringResource(R.string.composer_steer_hint)
                                        else stringResource(R.string.composer_hint, provider.label),
                                        style = textStyle, color = skin.inkMuted, maxLines = 1)
                                }
                                field()
                            }
                        })
                    if (canExpand) {
                        val expandLabel = stringResource(if (expandedInput) R.string.composer_collapse else R.string.composer_expand)
                        IconButton(onClick = { expandedInput = !expandedInput }, modifier = Modifier.size(32.dp)) {
                            Icon(if (expandedInput) Icons.Default.CloseFullscreen else Icons.Default.OpenInFull, expandLabel,
                                Modifier.size(16.dp), tint = skin.inkMuted)
                        }
                    }
                }
                val actions: @Composable () -> Unit = {
                    Row(horizontalArrangement = Arrangement.spacedBy(4.dp), verticalAlignment = Alignment.CenterVertically) {
                        val attachLabel = stringResource(R.string.attachment_add)
                        VoiceTooltip(attachLabel) {
                            IconButton(
                                onClick = { showAttachSheet = true },
                                enabled = canAttach && !dictating,
                                modifier = Modifier.semantics { contentDescription = attachLabel },
                            ) {
                                Icon(
                                    Icons.Default.AttachFile,
                                    attachLabel,
                                    tint = if (canAttach && !dictating) skin.accentInk else skin.inkMuted.copy(alpha = .5f),
                                )
                            }
                        }
                        val micLabel = stringResource(when {
                            voice.isListening -> R.string.voice_finish_input
                            canSteer -> R.string.voice_dictate_steer
                            else -> R.string.voice_dictate
                        })
                        VoiceTooltip(micLabel) {
                            val micEnabled = voice.isListening || (canDictate && !dictating)
                            IconButton(
                                onClick = {
                                    if (voice.isListening) voice.stopListening()
                                    else voice.startListening(biasHints = buildList {
                                        add(provider.label)
                                        capability?.models?.forEach {
                                            add(it.displayName)
                                            add(it.id)
                                        }
                                    }) { spoken, isFinal -> finishDictation(turn, spoken, isFinal) }
                                },
                                enabled = micEnabled,
                            ) {
                                Icon(if (voice.isListening) Icons.Default.Stop else Icons.Default.Mic, micLabel, tint = when {
                                    voice.isListening -> MaterialTheme.colorScheme.error
                                    micEnabled -> skin.accentInk
                                    else -> skin.inkMuted.copy(alpha = .5f)
                                })
                            }
                        }
                        // Keep the steering target in place even when the field is empty or the draft is in flight.
                        val sending = idle || canSteer || effectiveAction != ChatCommand.Send
                        if (!idle && turn != null) {
                            ComposerButton(skin, Icons.Default.Stop, stringResource(R.string.stop), quiet = sending,
                                enabled = canWrite && capability?.supportsInterrupt == true && thread.status != "stopping") {
                                studio.interruptTurn(thread.threadId, turn)
                            }
                        }
                        if (sending) {
                            ComposerButton(skin, Icons.Default.ArrowUpward, stringResource(if (canSteer) R.string.steer else R.string.send),
                                quiet = false, enabled = submitEnabled, busy = studio.commandPending && pendingDraft != null,
                                onClick = ::submitDisplayedText)
                        }
                    }
                }
                BoxWithConstraints(Modifier.fillMaxWidth().padding(start = 8.dp, end = 8.dp, bottom = 6.dp)) {
                    val narrow = maxWidth < 480.dp
                    var controls by rememberSaveable(thread.threadId) { mutableStateOf(false) }
                    // With the keyboard up on a phone, the settings fold into this one bar until they are asked for.
                    val typingBar = narrow && imeVisible && !controls
                    val ribbon: @Composable () -> Unit = {
                        if (!idle && (!narrow || controls)) Text(stringResource(R.string.applies_next_turn), Modifier.padding(start = 6.dp),
                            style = MaterialTheme.typography.labelSmall, color = skin.inkMuted)
                        SettingsRibbon(settings, capability, usable, allowApprovals, rateLimit, appliesNextTurn = !idle,
                            skin = skin, runningModel = thread.model, compact = narrow, expanded = controls, onChange = onSettings)
                    }
                    val controlsLabel = stringResource(R.string.composer_controls)
                    val controlsPill: @Composable (Boolean) -> Unit = { showLabel ->
                        Surface(selected = controls, onClick = { controls = !controls },
                            modifier = if (showLabel) Modifier else Modifier.sizeIn(minWidth = 38.dp, minHeight = 36.dp)
                                .semantics { contentDescription = controlsLabel },
                            shape = skin.chipShape,
                            color = skin.chip, contentColor = if (controls) skin.accentInk else skin.inkMuted,
                            border = BorderStroke(1.dp, if (controls) skin.accent else skin.chipBorder)) {
                            Row(Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp, Alignment.CenterHorizontally)) {
                                Icon(Icons.Default.Tune, null, Modifier.size(18.dp))
                                if (showLabel) Text(controlsLabel, style = MaterialTheme.typography.labelMedium, maxLines = 1)
                            }
                        }
                    }
                    Column {
                        if (narrow && !typingBar) ribbon()
                        Row(if (typingBar) Modifier.fillMaxWidth().height(44.dp) else Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically) {
                            if (typingBar) {
                                // The buttons to the right never shrink. Above the keyboard the settings pill is icon-only,
                                // so the model badge keeps room for its whole name instead of an ellipsis.
                                BoxWithConstraints(Modifier.weight(1f)) {
                                    val badgeRoom = maxWidth - 38.dp - 6.dp
                                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                        controlsPill(false)
                                        if (badgeRoom >= 56.dp) Surface(Modifier.weight(1f, fill = false), shape = CircleShape, color = skin.chip,
                                            contentColor = skin.inkMuted) {
                                            Text(settingsBadge(settings, capability, thread.model), Modifier.padding(horizontal = 8.dp, vertical = 3.dp),
                                                style = MaterialTheme.typography.labelSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                        }
                                    }
                                }
                            } else if (narrow) {
                                controlsPill(!controls)
                            }
                            if (!narrow || controls || typingBar) {
                                val paletteLabel = stringResource(R.string.slash_palette)
                                IconButton(onClick = { togglePalette("/") }, enabled = !dictating,
                                    modifier = Modifier.size(40.dp).semantics { contentDescription = paletteLabel }) {
                                    Text(stringResource(R.string.slash_symbol), color = skin.accentInk, fontFamily = FontFamily.Monospace)
                                }
                                // Only Codex invokes skills with '$'.
                                if (provider == Provider.Codex) {
                                    val skillsLabel = stringResource(R.string.skill_palette)
                                    IconButton(onClick = { togglePalette("$") }, enabled = !dictating,
                                        modifier = Modifier.size(40.dp).semantics { contentDescription = skillsLabel }) {
                                        Text(stringResource(R.string.skill_symbol), color = skin.accentInk, fontFamily = FontFamily.Monospace)
                                    }
                                }
                            }
                            if (!narrow) Column(Modifier.weight(1f)) { ribbon() } else if (!typingBar) Spacer(Modifier.weight(1f))
                            actions()
                        }
                    }
                }
            }
        }
    }
    if (showAttachSheet) {
        ModalBottomSheet(
            onDismissRequest = { showAttachSheet = false },
            containerColor = skin.composer,
            contentColor = skin.ink,
        ) {
            Column(Modifier.fillMaxWidth().padding(bottom = 20.dp)) {
                Text(
                    stringResource(R.string.attachment_sheet_title),
                    Modifier.padding(horizontal = 20.dp, vertical = 8.dp),
                    style = MaterialTheme.typography.titleMedium,
                    color = skin.ink,
                )
                AttachmentSheetRow(
                    icon = Icons.Default.PhotoLibrary,
                    title = stringResource(R.string.attachment_pick_media),
                    subtitle = stringResource(R.string.attachment_pick_media_sub),
                    skin = skin,
                ) {
                    showAttachSheet = false
                    mediaPicker.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageAndVideo))
                }
                AttachmentSheetRow(
                    icon = Icons.Default.Mic,
                    title = stringResource(R.string.attachment_record_audio),
                    subtitle = stringResource(R.string.attachment_record_audio_sub),
                    skin = skin,
                ) {
                    showAttachSheet = false
                    val granted = ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) ==
                        PackageManager.PERMISSION_GRANTED
                    if (granted) startAudioMemoRecording()
                    else recordPermLauncher.launch(Manifest.permission.RECORD_AUDIO)
                }
                AttachmentSheetRow(
                    icon = Icons.Default.FolderOpen,
                    title = stringResource(R.string.attachment_pick_files),
                    subtitle = stringResource(R.string.attachment_pick_files_sub),
                    skin = skin,
                ) {
                    showAttachSheet = false
                    docPicker.launch(arrayOf("*/*"))
                }
            }
        }
    }
}

@Composable
private fun AttachmentSheetRow(
    icon: ImageVector,
    title: String,
    subtitle: String,
    skin: ProviderChatSkin,
    onClick: () -> Unit,
) {
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick)
            .padding(horizontal = 20.dp, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Surface(shape = CircleShape, color = skin.chip, border = BorderStroke(1.dp, skin.chipBorder)) {
            Icon(icon, null, Modifier.padding(10.dp).size(20.dp), tint = skin.accentInk)
        }
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(title, style = MaterialTheme.typography.bodyLarge, color = skin.ink)
            Text(subtitle, style = MaterialTheme.typography.labelMedium, color = skin.inkMuted)
        }
    }
}

@Composable
private fun AudioMemoRecorderBar(
    elapsedSec: Int,
    skin: ProviderChatSkin,
    onCancel: () -> Unit,
    onStopAndAttach: () -> Unit,
) {
    val formatted = String.format(Locale.US, "%d:%02d", elapsedSec / 60, elapsedSec % 60)
    Row(
        Modifier
            .fillMaxWidth()
            .padding(start = 14.dp, end = 8.dp, top = 8.dp, bottom = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Surface(Modifier.size(10.dp), shape = CircleShape, color = MaterialTheme.colorScheme.error) {}
        Text(
            stringResource(R.string.attachment_recording),
            style = MaterialTheme.typography.labelLarge,
            color = skin.ink,
        )
        Text(
            formatted,
            fontFamily = FontFamily.Monospace,
            style = MaterialTheme.typography.labelLarge,
            color = skin.accentInk,
        )
        Spacer(Modifier.weight(1f))
        TextButton(onClick = onCancel, contentPadding = PaddingValues(horizontal = 8.dp)) {
            Text(stringResource(R.string.cancel))
        }
        TextButton(onClick = onStopAndAttach, contentPadding = PaddingValues(horizontal = 8.dp)) {
            Icon(Icons.Default.Stop, null, Modifier.size(16.dp))
            Spacer(Modifier.width(4.dp))
            Text(stringResource(R.string.attachment_record_stop_attach))
        }
    }
}

@Composable
private fun AttachmentPreviewStrip(
    attachments: List<PendingAttachment>,
    skin: ProviderChatSkin,
    onRemove: (String) -> Unit,
) {
    Row(
        Modifier
            .fillMaxWidth()
            .horizontalScroll(rememberScrollState())
            .padding(start = 10.dp, end = 10.dp, top = 8.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        for (att in attachments) {
            val isError = att.error != null
            val borderColor = if (isError) MaterialTheme.colorScheme.error else skin.chipBorder
            Surface(
                shape = RoundedCornerShape(10.dp),
                color = skin.chip,
                border = BorderStroke(1.dp, borderColor),
            ) {
                if (att.kind == "image" && att.localPath.isNotEmpty()) {
                    val thumb by produceState<Bitmap?>(initialValue = null, att.localPath) {
                        value = withContext(Dispatchers.IO) { decodeSampledBitmap(att.localPath, 160) }
                    }
                    Box(Modifier.size(64.dp)) {
                        if (thumb != null) {
                            Image(
                                bitmap = thumb!!.asImageBitmap(),
                                contentDescription = att.name,
                                contentScale = ContentScale.Crop,
                                modifier = Modifier.fillMaxSize(),
                            )
                        } else {
                            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                                CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp, color = skin.accentInk)
                            }
                        }
                        if (att.uploading) {
                            Box(
                                Modifier.fillMaxSize().background(Color.Black.copy(alpha = 0.42f)),
                                contentAlignment = Alignment.Center,
                            ) {
                                CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp, color = Color.White)
                            }
                        } else if (isError) {
                            Box(
                                Modifier.fillMaxSize().background(MaterialTheme.colorScheme.error.copy(alpha = 0.65f)),
                                contentAlignment = Alignment.Center,
                            ) {
                                Icon(Icons.Default.ErrorOutline, att.error, Modifier.size(20.dp), tint = Color.White)
                            }
                        }
                        Surface(
                            onClick = { onRemove(att.localId) },
                            shape = CircleShape,
                            color = Color.Black.copy(alpha = 0.65f),
                            modifier = Modifier.align(Alignment.TopEnd).padding(3.dp).size(20.dp),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(Icons.Default.Close, stringResource(R.string.attachment_remove), Modifier.size(13.dp), tint = Color.White)
                            }
                        }
                    }
                } else {
                    Row(
                        Modifier.height(64.dp).widthIn(min = 136.dp, max = 210.dp).padding(start = 10.dp, end = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        when {
                            att.uploading -> CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp, color = skin.accentInk)
                            isError -> Icon(Icons.Default.ErrorOutline, att.error, Modifier.size(20.dp), tint = MaterialTheme.colorScheme.error)
                            else -> Icon(
                                when (att.kind) {
                                    "video" -> Icons.Default.Videocam
                                    "audio" -> Icons.Default.AudioFile
                                    "pdf" -> Icons.Default.PictureAsPdf
                                    else -> Icons.Default.InsertDriveFile
                                },
                                null,
                                Modifier.size(20.dp),
                                tint = skin.accentInk,
                            )
                        }
                        Column(Modifier.weight(1f)) {
                            Text(
                                att.name,
                                style = MaterialTheme.typography.labelMedium,
                                color = skin.ink,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                when {
                                    att.uploading -> stringResource(R.string.attachment_uploading)
                                    isError -> att.error.orEmpty()
                                    else -> AttachmentRules.formatBytes(att.size)
                                },
                                style = MaterialTheme.typography.labelSmall,
                                color = if (isError) MaterialTheme.colorScheme.error else skin.inkMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        IconButton(onClick = { onRemove(att.localId) }, modifier = Modifier.size(28.dp)) {
                            Icon(Icons.Default.Close, stringResource(R.string.attachment_remove), Modifier.size(16.dp), tint = skin.inkMuted)
                        }
                    }
                }
            }
        }
    }
}

/** The model and effort a turn would run with, as the ribbon's model chip names them. */
@Composable
private fun settingsBadge(settings: ProviderSettings, capability: ProviderCapabilities?, runningModel: String?): String {
    val models = capability?.models.orEmpty()
    val names = remember(models) { models.associate { it.id to it.displayName } }
    val running = runningModel?.takeIf { it.isNotBlank() }
    // An inherited thread can be running a different model from the catalog default.
    val option = when {
        settings.model != null -> models.find { it.id == settings.model }
        running != null && settings !is ProviderSettings.Claude -> models.find { it.id == running }
        else -> null
    } ?: models.find { it.isDefault }.takeIf { settings.model == null }
    val chosen = settings.model ?: option?.id.takeIf { settings is ProviderSettings.Antigravity }
    val model = (chosen ?: running)?.let { SettingsRules.modelName(it, names) } ?: option?.displayName
        ?: stringResource(R.string.model_default)
    val hasEfforts = if (settings is ProviderSettings.Claude) option == null || option.supportedEfforts.isNotEmpty()
        else option?.supportedEfforts.orEmpty().isNotEmpty()
    val effort = (settings.effort ?: option?.defaultEffort)?.takeIf { hasEfforts }?.let { valueLabel(it) }
    return listOfNotNull(model, effort).joinToString(" · ")
}

/** Map the recognizer's useful RMS range to a visible bar height, even in silence. */
internal fun normalizeRmsDb(rmsDb: Float): Float {
    val minLevel = 0.15f
    if (!rmsDb.isFinite()) return minLevel
    val maxDb = 10f
    val fraction = (rmsDb.coerceIn(QUIET_RMS_DB, maxDb) - QUIET_RMS_DB) / (maxDb - QUIET_RMS_DB)
    return minLevel + (1f - minLevel) * fraction
}

/** Reads the microphone level in a scope of its own, so each new level redraws the bars and not the whole composer. */
@Composable
private fun LiveVoiceWaveform(voice: VoiceController, color: Color) {
    VoiceWaveform(rmsDb = voice.rmsDb, color = color)
}

@Composable
internal fun VoiceWaveform(rmsDb: Float, color: Color) {
    val level by animateFloatAsState(
        targetValue = normalizeRmsDb(rmsDb),
        animationSpec = tween(durationMillis = 90, easing = LinearOutSlowInEasing),
        label = "voice RMS",
    )
    val gains = remember { floatArrayOf(0.55f, 0.8f, 1f, 0.85f, 0.6f) }
    Canvas(Modifier.size(width = 31.dp, height = 20.dp)) {
        val barWidth = 3.dp.toPx()
        val step = (size.width - barWidth) / gains.lastIndex
        val rise = (size.height * level - barWidth).coerceAtLeast(0f)
        gains.forEachIndexed { index, gain ->
            val height = barWidth + rise * gain
            drawRoundRect(
                color = color,
                topLeft = Offset(step * index, (size.height - height) / 2f),
                size = Size(barWidth, height),
                cornerRadius = CornerRadius(barWidth / 2f),
            )
        }
    }
}

/**
 * The send or stop button in the skin's shape and colours: a black disc
 * for Codex, a terracotta rounded square for Claude, a Google Blue disc for
 * Antigravity. [quiet] is the secondary look Stop takes when Send sits beside it.
 */
@Composable
private fun ComposerButton(
    skin: ProviderChatSkin, icon: ImageVector, label: String, quiet: Boolean, enabled: Boolean, busy: Boolean = false,
    onClick: () -> Unit,
) {
    val container = if (quiet) skin.chip else skin.send
    Surface(onClick = onClick, enabled = enabled, modifier = Modifier.minimumInteractiveComponentSize().size(40.dp), shape = skin.sendShape,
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
