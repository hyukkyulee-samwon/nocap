package com.nocap.mobile.ui

import android.Manifest
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.media.MediaRecorder
import android.net.Uri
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
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowUpward
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.AudioFile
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
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Schedule
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material.icons.filled.AutoAwesome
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
import androidx.compose.ui.platform.LocalDensity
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
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import java.io.File
import java.util.Locale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext

/** Capture the target and draft when a voice send is requested. Both can change during decoding. */
internal data class VoiceSendTarget(
    val threadId: String, val epoch: String, val turn: String?, val lastCompleted: ULong?,
    val settings: ProviderSettings, val turnSettings: ProviderSettings?,
    val typed: String, val attachmentIds: List<String>,
) {
    fun canSend(current: VoiceSendTarget, confirmed: Boolean, autoSend: Boolean, explicit: Boolean) =
        confirmed && (autoSend || explicit) && this == current
}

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

/** One editor instance keeps the cursor and composing syllable intact as the keyboard opens. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun Composer(
    thread: HarnessThreadSummary, capability: ProviderCapabilities?, allowWrite: Boolean, canWrite: Boolean,
    allowApprovals: Boolean, settings: ProviderSettings, turnSettings: ProviderSettings?, rateLimit: LiveRateLimit?,
    onSendTurn: (String, ProviderSettings?, List<AttachmentRef>) -> Boolean, onSettings: (ProviderSettings) -> Unit, studio: NocapViewModel, skin: ProviderChatSkin,
    draft: Draft, voice: VoiceController, voiceInputPaused: Boolean, pendingApprovals: List<ApprovalRequest>,
    onSteerQueued: (String) -> Unit, onLocalCommand: (ChatCommand) -> Boolean, imeVisible: Boolean = false,
) {
    if (!allowWrite) {
        ReadOnlyBar()
        return
    }
    val context = LocalContext.current
    var value by draft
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

    fun toast(message: Int) = Toast.makeText(context, context.getString(message), Toast.LENGTH_SHORT).show()
    fun toastLimit() = Toast.makeText(context,
        context.getString(R.string.attachment_error_limit, AttachmentRules.MAX_ATTACHMENTS), Toast.LENGTH_SHORT).show()

    fun startAudioMemoRecording() {
        if (activeRecorder != null) return
        voice.cancelListening()
        val outputFile = studio.newRecordingFile()
        var recorder: MediaRecorder? = null
        try {
            recorder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) MediaRecorder(context)
                else @Suppress("DEPRECATION") MediaRecorder()
            recorder.setAudioSource(MediaRecorder.AudioSource.MIC)
            recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4)
            recorder.setAudioEncoder(MediaRecorder.AudioEncoder.AAC)
            recorder.setAudioEncodingBitRate(96_000)
            recorder.setAudioSamplingRate(44_100)
            recorder.setOutputFile(outputFile.absolutePath)
            recorder.prepare()
            recorder.start()
        } catch (_: Exception) {
            runCatching { recorder?.release() }
            runCatching { outputFile.delete() }
            toast(R.string.attachment_error_record)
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
        // Throws if nothing has been recorded yet.
        val stopped = runCatching { recorder.stop() }.isSuccess
        runCatching { recorder.release() }
        if (stopped && file != null && file.isFile && file.length() > 0L) {
            val name = "voice-memo-${System.currentTimeMillis() / 1000L}.m4a"
            if (!studio.stageAndUploadFile(thread.threadId, file, name, "audio/mp4")) toastLimit()
        } else {
            if (file != null) runCatching { file.delete() }
            toast(R.string.attachment_error_record)
        }
    }

    LaunchedEffect(recordingMemo) {
        while (recordingMemo) {
            recordingElapsedSec = ((SystemClock.elapsedRealtime() - recordingStartedMs) / 1000L).toInt().coerceAtLeast(0)
            delay(500)
        }
    }
    DisposableEffect(thread.threadId) {
        onDispose {
            releaseRecorder(deleteFile = true)
            // The draft outlives this field, but the syllable its keyboard was composing does not.
            draft.value = draft.value.copy(composition = null)
        }
    }

    // Android cuts off the microphone in the background, so what was said by then is attached instead of lost.
    LifecycleEventEffect(Lifecycle.Event.ON_STOP) { stopAndAttachAudioMemo() }

    fun attachPicked(uris: List<Uri>) {
        if (!studio.stageAndUploadUris(thread.threadId, uris)) toastLimit()
    }
    val mediaPicker = rememberLauncherForActivityResult(
        remember { ActivityResultContracts.PickMultipleVisualMedia(AttachmentRules.MAX_ATTACHMENTS) }, ::attachPicked)
    val docPicker = rememberLauncherForActivityResult(remember { ActivityResultContracts.OpenMultipleDocuments() }, ::attachPicked)
    val recordPermLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) startAudioMemoRecording()
        else toast(R.string.attachment_permission_denied)
    }

    val attachments = draft.attachments
    val attachmentsReady = ComposerRules.attachmentsReady(attachments)

    val focus = remember { FocusRequester() }
    val turn = thread.activeTurnId
    val canSteer = ComposerRules.canSteer(thread.provider, thread.status, turn, capability?.supportsSteer == true)
    val approvalPending = thread.awaitingApproval || pendingApprovals.isNotEmpty()
    val approvalTurn = approvalPending && turn != null
    val idle = !approvalPending && turn == null && thread.status in setOf("idle", "error")
    val reserved = studio.followUpFor(thread.threadId)
    var choice by remember(thread.threadId) { mutableStateOf<NextTurnRequest?>(null) }
    LaunchedEffect(reserved, value.text, attachments) {
        if (reserved != null && !reserved.unchanged(draft)) studio.cancelFollowUp(thread.threadId)
    }
    val usable = canWrite && capability?.available == true
    val permissions = remember(allowApprovals, thread.settings) { RibbonPermissions(allowApprovals, thread.settings) }
    val canAttach = reserved == null && usable && idle && !recordingMemo
    val canDictate = reserved == null && usable && (idle || canSteer || approvalTurn) && !voiceInputPaused && !recordingMemo
    val provider = thread.provider
    val action = remember(value.text, provider) { ComposerRules.dispatch(value.text, provider) }
    // Whether the last message arrived is still being worked out. Its text may yet come back to the field.
    val settlingLastSend = studio.commandFor("composer:${thread.threadId}")?.awaitingSnapshot == true
    fun canSubmitFor(text: String, current: ChatCommand = ComposerRules.dispatch(text, provider)) = reserved == null && when (current) {
        // Another provider's side command is explained above the field, never sent.
        is ChatCommand.Hint -> false
        ChatCommand.Diff, ChatCommand.Clear -> true
        ChatCommand.Fork, is ChatCommand.SideChat -> usable
        is ChatCommand.Plan -> usable && (current.prompt.isBlank() || idle && !settlingLastSend && attachmentsReady)
        ChatCommand.Send -> usable && !settlingLastSend && (idle || canSteer || approvalTurn) &&
            ComposerRules.canSubmitMessage(text, draft.attachments, !idle, permissions.requiresMacChange)
    }

    fun submit(overrideDraft: String? = null, queue: Boolean = false) {
        val typed = overrideDraft ?: value.text
        val current = ComposerRules.dispatch(typed, provider)
        if (!canSubmitFor(typed, current)) return
        if (current != ChatCommand.Send) {
            val planned = current is ChatCommand.Plan && current.prompt.isNotBlank()
            val files = attachments
            if (onLocalCommand(current)) {
                // A prompt sent in plan mode is a message like any other: it comes back if it does not arrive.
                if (planned) studio.draftSent(thread.threadId, typed, files) else value = TextFieldValue()
                manualPalette = null
            }
            return
        }
        if (approvalPending || (queue && turn != null)) {
            val request = NextTurnRequest(thread, pendingApprovals, typed, turnSettings)
            if (approvalPending) choice = request
            else studio.reserveFollowUp(request, decline = false)
            return
        }
        val text = ComposerRules.promptForSend(typed)
        val sendingAttachments = draft.attachments
        val queued = if (canSteer && turn != null) studio.steerTurn(thread.threadId, turn, text)
            else onSendTurn(text, turnSettings, sendingAttachments.mapNotNull { it.toRef() })
        if (queued) {
            if (canSteer && turn != null) onSteerQueued(turn)
            // Clears even mid-composition: the composing syllable was part of what was sent.
            studio.draftSent(thread.threadId, typed, sendingAttachments)
        }
    }

    fun voiceTarget() = VoiceSendTarget(thread.threadId, thread.epoch, turn, thread.lastCompletedSeq,
        settings, turnSettings, value.text, draft.attachments.map { it.localId })

    // A null queue means Stop (follow the auto-send preference). Send and Queue explicitly request delivery.
    val finishDictation by rememberUpdatedState<(VoiceSendTarget, String, Boolean, Boolean?) -> Unit> { target, spoken, isFinal, queue ->
        val send = target.canSend(voiceTarget(), isFinal, studio.voiceAutoSend, explicit = queue != null)
        val text = VoiceText.mergeTranscript(value.text, spoken)
        value = TextFieldValue(text, TextRange(text.length))
        if (send && canDictate && !studio.commandPending && ComposerRules.dispatch(text, provider) == ChatCommand.Send)
            submit(text, queue == true)
    }
    DisposableEffect(voice) { onDispose { voice.cancelListening() } }
    val dictating = voice.inputActive
    val voiceStopGuard = remember(voice) { ComposerRules.VoiceStopGuard() }
    var finishingSpeech by remember(voice, dictating) { mutableStateOf(false) }
    // Dictation is only ever previewed here. The draft itself is written once, when it ends and the field
    // is read-only, so a Hangul syllable still being composed is never rewritten under the keyboard.
    val fieldValue = if (voice.isListening && voice.partialText.isNotEmpty()) {
        val preview = VoiceText.mergeTranscript(value.text, voice.partialText)
        TextFieldValue(preview, TextRange(preview.length))
    } else value
    val effectiveText = fieldValue.text
    val effectiveAction = remember(effectiveText, provider) { ComposerRules.dispatch(effectiveText, provider) }
    val submitEnabled = !finishingSpeech && canSubmitFor(effectiveText, effectiveAction)
    val showSteerAttachmentsHint = canSteer && usable && !settlingLastSend && draft.sent == null && attachments.isNotEmpty() &&
        remember(effectiveText, attachments, permissions, thread.threadId, turnSettings) {
            ComposerRules.showSteerAttachmentsHint(effectiveText, attachments, permissions, thread.threadId, turnSettings)
        }
    fun submitDisplayedText(queue: Boolean = false) {
        if (finishingSpeech) return
        if (voice.usingKoAsr) {
            // The preview can lag the microphone. Drain the last audio before sending or queuing.
            if (!voiceStopGuard.finish(SystemClock.uptimeMillis())) return
            val target = voiceTarget()
            finishingSpeech = true
            voice.stopListening { spoken, isFinal -> finishDictation(target, spoken, isFinal, queue) }
            return
        }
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
            submit(textNow, queue)
            return
        }
        submit(queue = queue)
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
    val suggestionsBar: @Composable () -> Unit = {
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
    }
    choice?.let { request ->
        fun select(decline: Boolean) {
            choice = null
            studio.reserveFollowUp(request, decline)
        }
        val valid = request.matches(thread, pendingApprovals) && request.unchanged(draft)
        AlertDialog(
            onDismissRequest = { choice = null },
            title = { Text(stringResource(R.string.follow_up_title)) },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    request.approvals.singleOrNull()?.let { approval ->
                        val title = approvalTitle(approval)?.let { stringResource(it) } ?: approval.title
                        Text(title, maxLines = 2, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleSmall)
                    }
                    Text(stringResource(if (valid) R.string.follow_up_note else R.string.follow_up_changed))
                    if (valid) {
                        FilledTonalButton(onClick = { select(false) }, enabled = usable, modifier = Modifier.fillMaxWidth()) {
                            Text(stringResource(R.string.follow_up_keep))
                        }
                        if (allowApprovals && request.decline != null) {
                            OutlinedButton(onClick = { select(true) }, enabled = usable, modifier = Modifier.fillMaxWidth()) {
                                Text(stringResource(R.string.follow_up_decline), color = MaterialTheme.colorScheme.error)
                            }
                        }
                    }
                }
            },
            confirmButton = { TextButton(onClick = { choice = null }) { Text(stringResource(R.string.cancel)) } },
        )
    }
    val sending = idle || canSteer || approvalTurn || effectiveAction != ChatCommand.Send
    val stopTarget = ComposerRules.stopTarget(dictating, recordingMemo, !idle && turn != null)
    // Dictation uses the microphone slot. A recorded attachment has its own stop-and-attach button.
    val showTaskStop = stopTarget == ComposerRules.Stop.Task
    BoxWithConstraints(Modifier.fillMaxWidth().padding(horizontal = 10.dp).padding(top = 4.dp, bottom = 8.dp)) {
        val dock = ComposerRules.dock(maxWidth.value - 12, LocalDensity.current.fontScale,
            imeVisible || effectiveText.isNotEmpty() || dictating || attachments.isNotEmpty() || recordingMemo || palette,
            showTaskStop, sending)
        val previewHeight = dock.previewHeight(maxHeight.value - 8)
        Surface(shape = RoundedCornerShape(if (dock.inline) 28.dp else 22.dp), color = skin.composer, contentColor = skin.ink,
            shadowElevation = skin.composerElevation,
            border = BorderStroke(1.dp, if (focused) skin.composerFocusedBorder else skin.composerBorder)) {
            val preview: @Composable ColumnScope.() -> Unit = {
                if (reserved != null) {
                    Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                        val waiting = studio.decliningFor == thread.threadId
                        Text(stringResource(if (waiting) R.string.follow_up_check else R.string.follow_up_wait),
                            Modifier.weight(1f), style = MaterialTheme.typography.labelMedium, color = skin.accentInk)
                        TextButton(onClick = { studio.cancelFollowUp(thread.threadId) }) {
                            Text(stringResource(R.string.follow_up_cancel))
                        }
                    }
                } else suggestionsBar()
                if (dictating) Box(Modifier.padding(start = 16.dp, top = 8.dp)) {
                    val mode = stringResource(if (studio.voiceAutoSend) R.string.voice_auto_badge else R.string.voice_review_badge)
                    Pill(if (voice.usingKoAsr) "KoASR · $mode" else mode,
                        if (studio.voiceAutoSend) amber() else skin.accentInk)
                }
                if (voice.isListening) {
                    Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 6.dp),
                        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        LiveVoiceWaveform(voice, skin.accent)
                        val languageLabel = stringResource(R.string.voice_lang_switch)
                        Surface(onClick = voice::cycleLanguage, enabled = !finishingSpeech,
                            modifier = Modifier.semantics { contentDescription = languageLabel },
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
                    }
                    if (voice.partialText.isEmpty() && !finishingSpeech) Text(stringResource(R.string.voice_listening), Modifier.padding(horizontal = 16.dp),
                        color = skin.inkMuted, style = MaterialTheme.typography.labelMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                if (stopTarget == ComposerRules.Stop.AudioMemo) {
                    AudioMemoRecorderBar(
                        elapsedSec = recordingElapsedSec,
                        skin = skin,
                        onCancel = { releaseRecorder(deleteFile = true) },
                        onStopAndAttach = ::stopAndAttachAudioMemo,
                    )
                }
                if (permissions.requiresMacChange) {
                    Text(stringResource(R.string.composer_codex_permissions), Modifier.padding(horizontal = 16.dp),
                        color = skin.inkMuted, style = MaterialTheme.typography.labelMedium)
                }
                if (attachments.isNotEmpty()) {
                    AttachmentPreviewStrip(
                        attachments = attachments,
                        skin = skin,
                        onRetry = { studio.retryAttachment(thread.threadId, it) },
                        onRemove = { studio.removePendingAttachment(thread.threadId, it) },
                    )
                    // Files put back by a failed send can join ones added since.
                    if (attachments.size > AttachmentRules.MAX_ATTACHMENTS) {
                        Text(stringResource(R.string.attachment_error_limit, AttachmentRules.MAX_ATTACHMENTS),
                            Modifier.padding(start = 16.dp, end = 16.dp, top = 6.dp), color = MaterialTheme.colorScheme.error,
                            style = MaterialTheme.typography.labelMedium)
                    } else if (showSteerAttachmentsHint) {
                        Text(stringResource(R.string.composer_steer_attachments), Modifier.padding(horizontal = 16.dp),
                            color = skin.inkMuted, style = MaterialTheme.typography.labelMedium)
                    }
                }
            }
            Column {
                Column(Modifier.heightIn(max = previewHeight.dp).verticalScroll(rememberScrollState()), content = preview)
                val textStyle = skin.prose.copy(color = skin.ink, fontSize = 16.sp, lineHeight = 23.sp)
                var expandedInput by rememberSaveable(thread.threadId) { mutableStateOf(false) }
                var lineCount by remember { mutableIntStateOf(1) }
                val collapsedLines = if (imeVisible) 4 else 5
                val canExpand = lineCount > collapsedLines || expandedInput
                // The transparent spacer in the inline toolbar lets taps reach this same text field.
                Box(Modifier.fillMaxWidth().padding(horizontal = 6.dp, vertical = 4.dp)) {
                    val inset = if (dock.inline) Modifier.padding(start = 48.dp, end = (48 + dock.trailingDp).dp)
                        else Modifier.padding(bottom = dock.toolbarDp.dp)
                    Row(Modifier.fillMaxWidth().then(inset)
                        .pointerInput(dictating) {
                            if (!dictating) detectTapGestures {
                                focus.requestFocus()
                                keyboard?.show()
                            }
                        }
                        .padding(start = if (dock.inline) 2.dp else 10.dp, end = if (canExpand) 0.dp else 6.dp),
                        verticalAlignment = Alignment.CenterVertically) {
                        BasicTextField(fieldValue, {
                            // Read-only fields can still emit selection changes; don't save the live preview as the draft.
                            if (!voice.inputActive) {
                                if (reserved != null && it.text != value.text) studio.cancelFollowUp(thread.threadId)
                                value = it
                                manualPalette = null
                            }
                        },
                            Modifier.weight(1f).heightIn(min = 48.dp).focusRequester(focus).onPreviewKeyEvent { event ->
                                val enter = event.key == Key.Enter || event.key == Key.NumPadEnter
                                val queue = event.isAltPressed && turn != null && effectiveAction == ChatCommand.Send
                                if (enter && submitEnabled && ComposerRules.submitOnEnter(
                                        event.type == KeyEventType.KeyDown, event.nativeKeyEvent.repeatCount,
                                        event.isShiftPressed || event.isCtrlPressed || (event.isAltPressed && !queue) || event.isMetaPressed,
                                        composing = !dictating && fieldValue.composition != null,
                                        softKeyboard = (event.nativeKeyEvent.flags and android.view.KeyEvent.FLAG_SOFT_KEYBOARD) != 0,
                                    )) {
                                    submitDisplayedText(queue)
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
                                        Text(when {
                                            canSteer -> stringResource(R.string.composer_followup)
                                            dock.inline -> stringResource(R.string.composer_short_hint)
                                            else -> stringResource(R.string.composer_hint, provider.label)
                                        }, style = textStyle, color = skin.inkMuted, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                    }
                                    field()
                                }
                            })
                        if (canExpand) {
                            val expandLabel = stringResource(if (expandedInput) R.string.composer_collapse else R.string.composer_expand)
                            IconButton(onClick = { expandedInput = !expandedInput }) {
                                Icon(if (expandedInput) Icons.Default.CloseFullscreen else Icons.Default.OpenInFull, expandLabel,
                                    Modifier.size(16.dp), tint = skin.inkMuted)
                            }
                        }
                    }
                    val buttons: @Composable RowScope.() -> Unit = {
                        val toolsLabel = stringResource(R.string.composer_tools)
                        IconButton(onClick = { showAttachSheet = true }, enabled = reserved == null && !dictating && !recordingMemo,
                            modifier = Modifier.size(48.dp)) {
                            Icon(Icons.Default.Add, toolsLabel, Modifier.size(26.dp))
                        }
                        if (dock.inline) Spacer(Modifier.weight(1f))
                        val modelFallback = composerModelFallback(thread.settings, thread.model, capability?.models.orEmpty())
                        SettingsRibbon(settings, capability, usable && reserved == null, allowApprovals, rateLimit, appliesNextTurn = !idle,
                            modifier = if (dock.inline) Modifier.size(48.dp) else Modifier.weight(1f),
                            skin = skin, runningModel = modelFallback, compact = true, expanded = !dock.inline,
                            permissions = permissions, onChange = onSettings)
                    }
                    val actions: @Composable () -> Unit = {
                        if (stopTarget == ComposerRules.Stop.Dictation) {
                            val label = stringResource(R.string.voice_finish_input)
                            VoiceTooltip(label) {
                                FilledTonalIconButton(
                                    enabled = voice.isListening && !finishingSpeech,
                                    shape = skin.sendShape,
                                    colors = IconButtonDefaults.filledTonalIconButtonColors(
                                        containerColor = MaterialTheme.colorScheme.errorContainer,
                                        contentColor = MaterialTheme.colorScheme.onErrorContainer,
                                    ),
                                    onClick = {
                                        if (voice.isListening && !finishingSpeech && voiceStopGuard.finish(SystemClock.uptimeMillis())) {
                                            // Let Android correct the final word. finishDictation respects the auto-send preference.
                                            finishingSpeech = true
                                            voice.stopListening()
                                        }
                                    },
                                ) {
                                    if (finishingSpeech) CircularProgressIndicator(
                                        Modifier.size(18.dp).semantics { contentDescription = label }, strokeWidth = 2.dp,
                                        color = LocalContentColor.current)
                                    else Icon(Icons.Default.Stop, label, Modifier.size(20.dp))
                                }
                            }
                        } else {
                            val micLabel = stringResource(if (canSteer) R.string.voice_dictate_steer else R.string.voice_dictate)
                            VoiceTooltip(micLabel) {
                                IconButton(
                                    onClick = {
                                        if (voiceStopGuard.ready(SystemClock.uptimeMillis())) {
                                            val target = voiceTarget()
                                            voice.startListening(biasHints = buildList {
                                                add(provider.label)
                                                capability?.models?.forEach {
                                                    add(it.displayName)
                                                    add(it.id)
                                                }
                                            }) { spoken, isFinal -> finishDictation(target, spoken, isFinal, null) }
                                        }
                                    },
                                    enabled = canDictate,
                                ) {
                                    Icon(Icons.Default.Mic, micLabel, tint = if (canDictate) skin.accentInk else skin.inkMuted.copy(alpha = .5f))
                                }
                            }
                        }
                        if (showTaskStop && turn != null) {
                            ComposerButton(skin, Icons.Default.Stop, stringResource(R.string.stop), quiet = sending,
                                enabled = canWrite && capability?.supportsInterrupt == true && thread.status != "stopping") {
                                if (!voice.inputActive && !recordingMemo && voiceStopGuard.ready(SystemClock.uptimeMillis())) {
                                    studio.interruptTurn(thread.threadId, turn)
                                }
                            }
                        }
                        if (sending) {
                            ComposerButton(skin, Icons.Default.ArrowUpward, stringResource(if (canSteer) R.string.steer else R.string.send),
                                quiet = false, enabled = submitEnabled, busy = studio.commandPending && draft.sent != null,
                                onClick = { submitDisplayedText() })
                        }
                    }
                    Column(Modifier.align(Alignment.BottomCenter)) {
                        Row(Modifier.fillMaxWidth().height(48.dp), verticalAlignment = Alignment.CenterVertically) {
                            buttons()
                            if (!dock.split) actions()
                        }
                        if (dock.split) Row(Modifier.align(Alignment.End).height(48.dp),
                            verticalAlignment = Alignment.CenterVertically) { actions() }
                    }
                }
            }
        }
    }
    if (showAttachSheet) {
        ModalBottomSheet(
            onDismissRequest = { showAttachSheet = false },
            sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
            containerColor = skin.composer,
            contentColor = skin.ink,
        ) {
            Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(bottom = 20.dp)) {
                Text(
                    stringResource(R.string.composer_tools),
                    Modifier.padding(horizontal = 20.dp, vertical = 8.dp),
                    style = MaterialTheme.typography.titleMedium,
                    color = skin.ink,
                )
                if (canAttach && studio.attachmentRoom(thread.threadId) > 0) {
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
                    HorizontalDivider(Modifier.padding(horizontal = 20.dp), color = skin.divider)
                } else if (canAttach) {
                    Text(stringResource(R.string.attachment_error_limit, AttachmentRules.MAX_ATTACHMENTS),
                        Modifier.padding(horizontal = 20.dp, vertical = 8.dp), color = skin.inkMuted)
                }
                if (submitEnabled && turn != null && effectiveAction == ChatCommand.Send && !approvalPending) {
                    AttachmentSheetRow(Icons.Default.Schedule, stringResource(R.string.follow_up_queue),
                        stringResource(R.string.follow_up_note), skin) {
                        showAttachSheet = false
                        submitDisplayedText(queue = true)
                    }
                }
                AttachmentSheetRow(Icons.Default.Terminal, stringResource(R.string.slash_palette), null, skin) {
                    showAttachSheet = false
                    togglePalette("/")
                }
                if (provider == Provider.Codex) {
                    AttachmentSheetRow(Icons.Default.AutoAwesome, stringResource(R.string.skill_palette), null, skin) {
                        showAttachSheet = false
                        togglePalette("$")
                    }
                }
            }
        }
    }
}

@Composable
private fun AttachmentSheetRow(
    icon: ImageVector,
    title: String,
    subtitle: String?,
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
            if (subtitle != null) Text(subtitle, style = MaterialTheme.typography.labelMedium, color = skin.inkMuted)
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun AudioMemoRecorderBar(
    elapsedSec: Int,
    skin: ProviderChatSkin,
    onCancel: () -> Unit,
    onStopAndAttach: () -> Unit,
) {
    val formatted = String.format(Locale.US, "%d:%02d", elapsedSec / 60, elapsedSec % 60)
    FlowRow(
        Modifier
            .fillMaxWidth()
            .padding(start = 14.dp, end = 8.dp, top = 8.dp, bottom = 2.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        // Keep the timer visible as the label wraps. Each button can move to its own line.
        Row(Modifier.align(Alignment.CenterVertically), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Surface(Modifier.size(10.dp), shape = CircleShape, color = MaterialTheme.colorScheme.error) {}
            Text(stringResource(R.string.attachment_recording), Modifier.weight(1f, fill = false),
                style = MaterialTheme.typography.labelLarge, color = skin.ink)
            Text(formatted, fontFamily = FontFamily.Monospace,
                style = MaterialTheme.typography.labelLarge, color = skin.accentInk)
        }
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
    onRetry: (String) -> Unit,
    onRemove: (String) -> Unit,
) {
    Row(
        Modifier
            .fillMaxWidth()
            .horizontalScroll(rememberScrollState())
            .padding(start = 10.dp, end = 10.dp, top = 8.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        for (att in attachments) key(att.localId) {
            val isError = att.error != null
            val borderColor = if (isError) MaterialTheme.colorScheme.error else skin.chipBorder
            Surface(
                shape = RoundedCornerShape(10.dp),
                color = skin.chip,
                border = BorderStroke(1.dp, borderColor),
            ) {
                // A failed one needs the room to say why.
                if (att.kind == "image" && att.localPath.isNotEmpty() && !isError) {
                    var undecodable by remember(att.localPath) { mutableStateOf(false) }
                    val thumb by produceState<Bitmap?>(initialValue = null, att.localPath) {
                        val decoded = withContext(Dispatchers.IO) { decodeSampledBitmap(att.localPath, 160) }
                        if (decoded != null) value = decoded else undecodable = true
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
                                if (undecodable) Icon(Icons.Default.PhotoLibrary, att.name, Modifier.size(22.dp), tint = skin.accentInk)
                                else CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp, color = skin.accentInk)
                            }
                        }
                        if (att.uploading) {
                            Box(
                                Modifier.fillMaxSize().background(Color.Black.copy(alpha = 0.42f)),
                                contentAlignment = Alignment.Center,
                            ) {
                                CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp, color = Color.White)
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
                        Modifier.height(64.dp).widthIn(min = 136.dp, max = if (isError) 270.dp else 210.dp).padding(start = 10.dp, end = 4.dp),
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
                                maxLines = if (isError) 2 else 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        if (att.canRetry) IconButton(onClick = { onRetry(att.localId) }, modifier = Modifier.size(32.dp)) {
                            Icon(Icons.Default.Refresh, stringResource(R.string.attachment_retry), Modifier.size(18.dp), tint = skin.accentInk)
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

/** Clearing a Codex override asks the Mac for its default. A resumed chat with no override keeps its model. */
internal fun composerModelFallback(
    applied: ProviderSettings, runningModel: String?, models: List<ModelOption>,
): String? = if (applied is ProviderSettings.Codex && applied.model != null) {
    models.find { it.isDefault }?.id
} else runningModel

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
        color = if (enabled || busy) container else skin.ink.copy(alpha = .10f),
        contentColor = if (!enabled && !busy) skin.inkMuted else if (quiet) skin.ink else skin.onSend,
        border = if (quiet) BorderStroke(1.dp, skin.chipBorder) else null) {
        Box(contentAlignment = Alignment.Center) {
            // The field is already empty, so the spinner is what says the message is on its way.
            if (busy) CircularProgressIndicator(Modifier.size(18.dp).semantics { contentDescription = label }, strokeWidth = 2.dp,
                color = LocalContentColor.current)
            else Icon(icon, label, Modifier.size(20.dp))
        }
    }
}
