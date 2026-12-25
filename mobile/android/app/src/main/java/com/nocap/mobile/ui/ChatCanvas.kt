package com.nocap.mobile.ui

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Matrix
import android.media.ExifInterface
import android.media.MediaMetadataRetriever
import android.media.MediaPlayer
import android.net.Uri
import android.widget.MediaController
import android.widget.Toast
import android.widget.VideoView
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.OpenInNew
import androidx.compose.material.icons.filled.AudioFile
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.InsertDriveFile
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PictureAsPdf
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Share
import androidx.compose.material.icons.filled.Videocam
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.core.content.FileProvider
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import java.io.File
import java.util.Locale
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement

private val PrettyJson = Json { prettyPrint = true }

// Titles every harness gives a reasoning item. Only a real summary is worth showing beside the label.
private val genericReasoningTitles = setOf("Thinking", "Reasoning", "Thought")

/** An operation occupies one punch. No animation, even while the queue is waiting. */
@Composable
internal fun PunchedTape(steps: List<TapeStep>, waiting: Boolean, activity: String? = null, modifier: Modifier = Modifier) {
    val current = remember(activity) { TapeRules.activity(activity) }
    val labels = if (current == null || current == steps.lastOrNull()) steps else (steps + current).takeLast(4)
    if (labels.isEmpty() && !waiting) return
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    Row(modifier, verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
        if (labels.isNotEmpty()) Row(Modifier.weight(1f, fill = false).horizontalScroll(rememberScrollState()),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
            for (step in labels) {
                Box(Modifier.size(4.dp).border(1.dp, muted.copy(alpha = .6f), CircleShape))
                Text(stringResource(when (step) {
                    TapeStep.Plan -> R.string.tape_plan
                    TapeStep.Read -> R.string.tape_read
                    TapeStep.Edit -> R.string.tape_edit
                    TapeStep.Test -> R.string.tape_test
                    TapeStep.Run -> R.string.tape_run
                    TapeStep.Tool -> R.string.tape_tool
                }), style = MaterialTheme.typography.labelSmall, fontFamily = FontFamily.Monospace, color = muted)
            }
        }
        if (waiting) {
            val label = stringResource(R.string.needs_approval)
            Text("◆", Modifier.semantics { contentDescription = label }, style = MaterialTheme.typography.labelMedium,
                color = Color(0xFFF97316))
        }
    }
}

@Composable
internal fun ChatCanvas(
    snapshot: ThreadSnapshot?, skin: ProviderChatSkin, modifier: Modifier = Modifier,
    externalWorking: Boolean = false, externalActivity: String? = null,
    showWorkingFooter: Boolean = true, live: Boolean = true,
    loadAttachment: AttachmentLoader = AttachmentLoader.None,
) {
    // Bookkeeping items the Mac publishes for its own use would draw as empty cards.
    val rowMemory = remember { RowMemory() }
    val rows = remember(snapshot?.items, snapshot?.pendingApprovals) {
        val pending = snapshot?.pendingApprovals.orEmpty()
        rowMemory.settle(ToolCallRules.groupSteps(snapshot?.items.orEmpty().filter(TranscriptRules::visible).map { item ->
            if (item.kind == "command" && pending.any { request ->
                    request.itemId == item.id || (request.itemId == null && request.command != null &&
                        request.command == item.command && request.turnId == item.turnId && item.status !in completedStatuses)
                }) item.copy(status = "pending") else item
        }))
    }
    val latestTurnId = remember(snapshot?.items) { snapshot?.items?.lastOrNull { it.turnId != null }?.turnId }
    val activeTurnId = if (externalWorking) latestTurnId else snapshot?.thread?.activeTurnId
    val threadStatus = snapshot?.thread?.status?.lowercase().orEmpty()
    val threadWorking = (activeTurnId != null && threadStatus !in setOf("idle", "error")) ||
        threadStatus in setOf("running", "in_progress", "inprogress", "stopping", "starting", "initializing")
    val isWorking = live && (threadWorking || externalWorking)
    val planTurnId = if (isWorking) activeTurnId ?: latestTurnId else latestTurnId
    val fallbackPlan = remember(snapshot?.latestPlan, rows, planTurnId) {
        val plan = snapshot?.latestPlan.orEmpty()
        plan.takeUnless { rows.any { group ->
            group.any { it.kind == "plan" && it.planSteps.isNotEmpty() && it.turnId == planTurnId }
        } }.orEmpty()
    }
    val streamingReply = StreamingReply(
        active = isWorking && (activeTurnId != null || snapshot?.thread?.status in setOf("running", "needs_approval", "stopping")),
        turnId = activeTurnId,
    )
    val liveSummary = remember(snapshot?.items, activeTurnId, externalActivity, isWorking, showWorkingFooter) {
        if (isWorking && showWorkingFooter) TranscriptRules.liveWorkSummary(snapshot?.items.orEmpty(), activeTurnId, externalActivity) else null
    }
    if (rows.isEmpty() && fallbackPlan.isEmpty() && !isWorking) {
        // Each app greets an empty chat with its own mark.
        Column(modifier.fillMaxWidth().padding(24.dp), verticalArrangement = Arrangement.spacedBy(16.dp, Alignment.CenterVertically),
            horizontalAlignment = Alignment.CenterHorizontally) {
            ProviderEmblem(skin.provider, size = 44.dp, dark = skin.dark)
            Text(stringResource(if (snapshot == null) R.string.transcript_waiting else R.string.transcript_empty),
                color = skin.inkMuted, style = skin.prose, fontFamily = skin.titleFont, textAlign = TextAlign.Center)
        }
        return
    }

    val list = rememberLazyListState()
    var expandedGroups by rememberSaveable { mutableStateOf(arrayListOf<String>()) }
    val footer = rows.size + rows.sumOf { if (it.size > 1 && it.first().id in expandedGroups) it.size else 0 } +
        if (fallbackPlan.isNotEmpty()) 1 else 0
    val scope = rememberCoroutineScope()
    val threshold = with(LocalDensity.current) { 72.dp.roundToPx() }
    var following by rememberSaveable { mutableStateOf(true) }
    LaunchedEffect(list, threshold) {
        snapshotFlow {
            val layout = list.layoutInfo
            val last = layout.visibleItemsInfo.lastOrNull()
            val nearEnd = last != null && last.index >= layout.totalItemsCount - 2 &&
                last.offset + last.size <= layout.viewportEndOffset + threshold
            list.isScrollInProgress to nearEnd
        }.collect { (scrolling, nearEnd) ->
            if (scrolling) following = nearEnd
        }
    }
    // What the reader just sent belongs on screen, wherever they had scrolled to.
    val lastSent = rows.lastOrNull { it.first().isFromUser }?.first()?.id
    var seenSent by rememberSaveable { mutableStateOf(lastSent) }
    LaunchedEffect(lastSent) {
        if (lastSent != seenSent) {
            seenSent = lastSent
            if (lastSent != null) following = true
        }
    }
    // A key of the follow below, so a viewport shrunk by the keyboard (or a collapsing banner) scrolls back to the newest lines.
    val viewport by remember { derivedStateOf { list.layoutInfo.viewportSize.height } }
    LaunchedEffect(rows.size, rows.lastOrNull(), liveSummary, isWorking, following, viewport) {
        // Anchor the small footer so even a single, screen-tall streaming
        // message follows to its final line. A forward list leaves history
        // stationary as text is appended below the reader.
        if (following && !list.isScrollInProgress) list.requestScrollToItem(footer)
    }
    val awayFromEnd by remember { derivedStateOf { list.canScrollForward } }
    Box(modifier.fillMaxWidth()) {
        CompositionLocalProvider(LocalChatSkin provides skin, LocalContentColor provides skin.ink) {
            LazyColumn(Modifier.fillMaxSize(), state = list,
                contentPadding = PaddingValues(horizontal = 16.dp, vertical = 14.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp)) {
                rows.forEachIndexed { index, steps ->
                    val first = steps.first()
                    val id = first.id
                    // groupSteps only combines items from the same turn.
                    val stepWorking = isWorking && (activeTurnId == null || first.turnId == null || first.turnId == activeTurnId)
                    val expanded = steps.size > 1 && id in expandedGroups
                    val rowType = if (first.isFromUser) "user" else if (steps.size > 1) "steps" else first.kind
                    item(key = "row:$id", contentType = rowType) {
                        ChatRow(steps, skin, opensReply = index == 0 || rows[index - 1].last().isFromUser,
                            expanded = expanded, isWorking = stepWorking, streamingReply = streamingReply,
                            loadAttachment = loadAttachment) {
                            if (!expanded) following = false
                            expandedGroups = ArrayList(expandedGroups).apply { if (expanded) remove(id) else add(id) }
                        }
                    }
                    if (expanded) items(steps, key = { "step:${it.id}" }, contentType = { "step:${it.kind}" }) { step ->
                        Column(Modifier.fillMaxWidth().padding(start = 12.dp)) {
                            ChatItemBody(step, skin, stepWorking, streamingReply, loadAttachment)
                        }
                    }
                }
                if (fallbackPlan.isNotEmpty()) {
                    item(key = "fallback:plan") {
                        ChatCard(skin) {
                            PlanContent(stringResource(R.string.plan), fallbackPlan, skin, isWorking)
                        }
                    }
                }
                item(key = 0) {
                    if (showWorkingFooter && isWorking) {
                        LiveWorkingFooterCard(
                            skin = skin,
                            macLive = externalWorking && !threadWorking,
                            stopping = threadStatus == "stopping",
                            summary = liveSummary,
                        )
                    } else {
                        Spacer(Modifier.height(1.dp))
                    }
                }
            }
        }
        // Floats over the transcript so it never shifts the composer.
        AnimatedVisibility(!following && awayFromEnd, Modifier.align(Alignment.BottomCenter).padding(bottom = 10.dp),
            enter = fadeIn(), exit = fadeOut()) {
            Surface(onClick = {
                following = true
                scope.launch { list.animateScrollToItem(footer) }
            }, modifier = Modifier.size(38.dp), shape = CircleShape, color = skin.composer, contentColor = skin.ink,
                border = BorderStroke(1.dp, skin.composerBorder), shadowElevation = 3.dp) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(Icons.Default.KeyboardArrowDown, stringResource(R.string.scroll_to_latest), Modifier.size(22.dp))
                }
            }
        }
    }
}

private val ChatItem.isFromUser get() = kind == "message" && role == "user"

/** Hands back the same list instance for every row that did not change, so Compose skips it while another row streams. */
private class RowMemory {
    private var rows: Map<String, List<ChatItem>> = emptyMap()

    fun settle(next: List<List<ChatItem>>): List<List<ChatItem>> {
        // Copied, because a row is a view that would otherwise keep its whole transcript alive.
        val settled = next.map { row -> rows[row.first().id]?.takeIf { it == row } ?: row.toList() }
        rows = settled.associateBy { it.first().id }
        return settled
    }
}

/** The turn whose reply is still being written, if [active]. */
private data class StreamingReply(val active: Boolean, val turnId: String?) {
    fun covers(item: ChatItem) = active && item.status.isNullOrBlank() && item.turnId == turnId
}

@Composable
private fun LiveWorkingFooterCard(
    skin: ProviderChatSkin,
    macLive: Boolean,
    stopping: Boolean,
    summary: String?,
) {
    val stripeColor = StatusColors.Working
    val accentInk = if (skin.accentInk == skin.ink) StatusColors.ink(AgentInboxStatus.Working, skin.dark) else skin.accentInk
    val headline = stringResource(
        when {
            stopping -> R.string.chat_banner_stopping
            macLive -> R.string.chat_banner_working_mac
            else -> R.string.chat_banner_working
        }
    )
    val detail = summary?.takeIf { it.isNotBlank() }
        ?: stringResource(if (macLive) R.string.chat_banner_working_mac_sub else R.string.chat_banner_working_sub)
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = skin.cardShape,
        color = skin.card,
        contentColor = skin.ink,
        border = BorderStroke(1.dp, stripeColor.copy(alpha = 0.42f)),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .drawBehind {
                    drawRect(stripeColor, Offset.Zero, Size(3.5.dp.toPx(), size.height))
                }
                .padding(start = 14.dp, end = 12.dp, top = 11.dp, bottom = 11.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            CircularProgressIndicator(
                modifier = Modifier.size(16.dp),
                strokeWidth = 2.dp,
                color = stripeColor,
            )
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    PulseDot(stripeColor, active = true)
                    Text(
                        headline,
                        style = MaterialTheme.typography.labelLarge,
                        fontWeight = FontWeight.Bold,
                        color = skin.ink,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Text(
                    detail,
                    style = MaterialTheme.typography.bodySmall,
                    color = skin.inkMuted,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            if (macLive) {
                Surface(
                    shape = CircleShape,
                    color = stripeColor.copy(alpha = 0.14f),
                    contentColor = accentInk,
                ) {
                    Text(
                        stringResource(R.string.chat_live_sync_badge),
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp),
                        style = MaterialTheme.typography.labelSmall,
                        fontWeight = FontWeight.Bold,
                        maxLines = 1,
                    )
                }
            }
        }
    }
}

@Composable
private fun ReplyActions(item: ChatItem, skin: ProviderChatSkin) {
    @Suppress("DEPRECATION") val clipboard = LocalClipboardManager.current
    var copyAttempt by remember(item.id, item.text) { mutableIntStateOf(0) }
    val copied = copyAttempt != 0
    LaunchedEffect(copyAttempt) {
        if (copied) {
            delay(1500)
            copyAttempt = 0
        }
    }
    Row(horizontalArrangement = Arrangement.spacedBy(2.dp), verticalAlignment = Alignment.CenterVertically) {
        val label = stringResource(if (copied) R.string.copied else R.string.copy)
        VoiceTooltip(label) {
            IconButton(onClick = {
                clipboard.setText(AnnotatedString(item.text))
                copyAttempt++
            }) {
                Icon(if (copied) Icons.Default.Check else Icons.Outlined.ContentCopy,
                    label, Modifier.size(18.dp), tint = if (copied) skin.accentInk else skin.inkMuted)
            }
        }
    }
}

@Composable
private fun ChatRow(
    steps: List<ChatItem>, skin: ProviderChatSkin, opensReply: Boolean, expanded: Boolean,
    isWorking: Boolean, streamingReply: StreamingReply,
    loadAttachment: AttachmentLoader, onToggle: () -> Unit,
) {
    val item = steps.first()
    if (item.isFromUser) {
        val attachments = remember(item.metadata) { AttachmentRules.parseAttachments(item.metadata) }
        UserMessage(item.text, attachments, skin, loadAttachment)
        return
    }
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        if (opensReply) Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            ProviderEmblem(skin.provider, size = 20.dp, dark = skin.dark)
            Text(skin.provider.label, color = skin.ink, style = MaterialTheme.typography.labelLarge, fontFamily = skin.titleFont,
                fontWeight = FontWeight.SemiBold)
        }
        if (steps.size == 1) ChatItemBody(item, skin, isWorking, streamingReply, loadAttachment)
        else StepGroup(steps, skin, expanded, isWorking, onToggle)
    }
}

@Composable
private fun StepGroup(steps: List<ChatItem>, skin: ProviderChatSkin, expanded: Boolean, isWorking: Boolean, onToggle: () -> Unit) {
    val counts = remember(steps) { ToolCallRules.countSteps(steps) }
    val active = if (isWorking) steps.lastOrNull { isRunningStatus(it.status) } else null
    val finished = steps.all { it.status?.lowercase() in completedStatuses }
    val parts = listOfNotNull(
        pluralStringResource(if (finished) R.plurals.chat_steps_done else R.plurals.chat_steps, steps.size, steps.size),
        // Antigravity sums a finished run up by its tool calls.
        if (finished && skin.provider == Provider.Antigravity && counts.tools > 0)
            pluralStringResource(R.plurals.chat_tools_called, counts.tools, counts.tools) else null,
        if (counts.commands > 0) pluralStringResource(R.plurals.chat_commands, counts.commands, counts.commands) else null,
        if (counts.files > 0) pluralStringResource(R.plurals.chat_files, counts.files, counts.files) else null,
    )
    val stateLabel = stringResource(if (expanded) R.string.steps_expanded else R.string.steps_collapsed)
    Surface(onClick = onToggle, modifier = Modifier.semantics { stateDescription = stateLabel },
        shape = skin.cardShape, color = skin.card, contentColor = skin.ink, border = BorderStroke(1.dp, skin.cardBorder)) {
        Row(Modifier.fillMaxWidth().padding(12.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            PulseDot(if (steps.any { it.status?.lowercase() in failedStatuses }) MaterialTheme.colorScheme.error else skin.pulse,
                active = isWorking && !expanded && active != null)
            Column(Modifier.weight(1f)) {
                Text(parts.joinToString(" · "), style = MaterialTheme.typography.labelLarge)
                if (active != null) Text(active.title?.takeIf(String::isNotBlank) ?: ToolCallRules.toolName(active)
                    ?: ToolCallRules.argument(active.command, active.metadata) ?: statusLabel(active.status).orEmpty(),
                    maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.labelSmall, color = skin.inkMuted)
            }
            Chevron(expanded, skin.inkMuted)
        }
    }
}

@Composable
private fun ChatItemBody(
    item: ChatItem, skin: ProviderChatSkin, isWorking: Boolean,
    streamingReply: StreamingReply,
    loadAttachment: AttachmentLoader,
) {
    when (item.kind) {
        "message" -> {
            if (item.role != "assistant") Text(SettingsRules.prettify(item.role), color = skin.inkMuted,
                style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold)
            val attachments = remember(item.metadata) { AttachmentRules.parseAttachments(item.metadata) }
            if (attachments.isNotEmpty()) {
                AttachmentGallery(attachments, skin, loadAttachment)
            }
            if (item.text.isNotBlank() || attachments.isEmpty()) {
                MarkdownText(item.text, style = skin.prose, skin = skin)
            }
            if (!streamingReply.covers(item) && VoiceText.isCompletedReply(item)) ReplyActions(item, skin)
        }
        "reasoning" -> ReasoningStep(item, skin, isWorking)
        "tool_call", "subagent" -> ToolStep(item, skin, isWorking)
        "command" -> CommandStep(item, skin, isWorking)
        "diff", "file_change" -> ChangeStep(item, skin, isWorking)
        "plan" -> ChatCard(skin) {
            PlanContent(item.title ?: stringResource(R.string.plan), item.planSteps, skin, isWorking)
            if (item.text.isNotEmpty()) MarkdownText(item.text, style = MaterialTheme.typography.bodyMedium)
        }
        else -> ChatCard(skin) {
            val error = item.kind == "error"
            Text(item.title ?: when (item.kind) {
                "error" -> stringResource(R.string.error)
                "artifact" -> stringResource(R.string.artifact)
                else -> SettingsRules.prettify(item.kind)
            }, color = if (error) MaterialTheme.colorScheme.error else skin.accentInk, style = MaterialTheme.typography.titleSmall)
            if (item.text.isNotEmpty()) MarkdownText(item.text, style = MaterialTheme.typography.bodyMedium)
            item.metadata?.let { RawDetails(it) }
        }
    }
}

/** What the user typed, shown verbatim: a glob or a snake_case name is not emphasis. */
@Composable
private fun UserMessage(
    text: String,
    attachments: List<ChatAttachment>,
    skin: ProviderChatSkin,
    loadAttachment: AttachmentLoader,
) {
    Box(Modifier.fillMaxWidth(), contentAlignment = if (skin.userAlignEnd) Alignment.CenterEnd else Alignment.CenterStart) {
        // A fixed inset on the far side keeps the reader's turns visibly their own on a narrow phone.
        Surface(Modifier.padding(start = if (skin.userAlignEnd) 48.dp else 0.dp, end = if (skin.userAlignEnd) 0.dp else 48.dp)
            .widthIn(max = skin.userMaxWidth), shape = skin.userShape, color = skin.userBubble, contentColor = skin.userInk,
            border = skin.userBubbleBorder?.let { BorderStroke(1.dp, it) }) {
            Column(
                Modifier.padding(start = if (skin.userPrompt) 13.dp else 15.dp, end = 15.dp, top = 10.dp, bottom = 11.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (attachments.isNotEmpty()) {
                    AttachmentGallery(attachments, skin, loadAttachment)
                }
                if (text.isNotBlank() || attachments.isEmpty()) {
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        // Sits on the first line of text, however many lines follow.
                        if (skin.userPrompt) PromptChevron(skin.accent, Modifier.padding(top = 5.dp))
                        SelectionContainer { Text(text, style = skin.prose) }
                    }
                }
            }
        }
    }
}

/** Where a transcript gets the files of its messages. [cached] looks only on this phone; calling the loader also downloads. */
@Stable
internal class AttachmentLoader(val cached: suspend (String) -> File?, private val download: suspend (String) -> File?) {
    suspend operator fun invoke(id: String): File? = download(id)

    companion object {
        val None = AttachmentLoader({ null }, { null })
    }
}

/** How a photo has to be turned to show as it was taken: clockwise, and then mirrored left to right. */
internal data class PhotoTurn(val degrees: Float, val mirrored: Boolean) {
    companion object {
        /** [orientation] is the photo's EXIF value. Null if it needs no turning. */
        fun of(orientation: Int): PhotoTurn? = when (orientation) {
            ExifInterface.ORIENTATION_FLIP_HORIZONTAL -> PhotoTurn(0f, true)
            ExifInterface.ORIENTATION_ROTATE_180 -> PhotoTurn(180f, false)
            ExifInterface.ORIENTATION_FLIP_VERTICAL -> PhotoTurn(180f, true)
            ExifInterface.ORIENTATION_TRANSPOSE -> PhotoTurn(90f, true)
            ExifInterface.ORIENTATION_ROTATE_90 -> PhotoTurn(90f, false)
            ExifInterface.ORIENTATION_TRANSVERSE -> PhotoTurn(270f, true)
            ExifInterface.ORIENTATION_ROTATE_270 -> PhotoTurn(270f, false)
            else -> null
        }
    }
}

/** Reads a photo at no more than [maxDimPx] a side, the right way up. BitmapFactory itself ignores the EXIF orientation. */
internal fun decodeSampledBitmap(path: String, maxDimPx: Int): Bitmap? = runCatching {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeFile(path, bounds)
    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
    var sample = 1
    val largest = maxOf(bounds.outWidth, bounds.outHeight)
    while (largest / sample > maxDimPx) {
        sample *= 2
    }
    val decoded = BitmapFactory.decodeFile(path, BitmapFactory.Options().apply { inSampleSize = sample }) ?: return null
    // Not every format has EXIF data to read.
    val orientation = runCatching {
        ExifInterface(path).getAttributeInt(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL)
    }.getOrDefault(ExifInterface.ORIENTATION_NORMAL)
    val turn = PhotoTurn.of(orientation) ?: return decoded
    val matrix = Matrix().apply {
        postRotate(turn.degrees)
        if (turn.mirrored) postScale(-1f, 1f)
    }
    Bitmap.createBitmap(decoded, 0, 0, decoded.width, decoded.height, matrix, true).also { if (it !== decoded) decoded.recycle() }
}.getOrNull()

internal fun extractVideoThumbnail(file: File): Bitmap? {
    val retriever = MediaMetadataRetriever()
    return try {
        retriever.setDataSource(file.absolutePath)
        retriever.getFrameAtTime(0L, MediaMetadataRetriever.OPTION_CLOSEST_SYNC)
    } catch (_: Exception) {
        null
    } finally {
        runCatching { retriever.release() }
    }
}

private fun formatDurationMs(ms: Int): String {
    val totalSec = (ms.coerceAtLeast(0)) / 1000
    val min = totalSec / 60
    val sec = totalSec % 60
    return String.format(Locale.US, "%d:%02d", min, sec)
}

private fun attachmentContentUri(context: Context, file: File): Uri =
    FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", file)

private fun openAttachmentExternally(context: Context, file: File, mime: String) {
    try {
        val uri = attachmentContentUri(context, file)
        val intent = Intent(Intent.ACTION_VIEW)
            .setDataAndType(uri, mime.ifBlank { "*/*" })
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        context.startActivity(intent)
    } catch (_: ActivityNotFoundException) {
        Toast.makeText(context, context.getString(R.string.attachment_no_app), Toast.LENGTH_SHORT).show()
    } catch (_: Exception) {
        Toast.makeText(context, context.getString(R.string.attachment_open_failed), Toast.LENGTH_SHORT).show()
    }
}

private fun shareAttachmentFile(context: Context, file: File, mime: String, name: String) {
    try {
        val uri = attachmentContentUri(context, file)
        val intent = Intent(Intent.ACTION_SEND)
            .setType(mime.ifBlank { "*/*" })
            .putExtra(Intent.EXTRA_STREAM, uri)
            .putExtra(Intent.EXTRA_TITLE, name)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        context.startActivity(Intent.createChooser(intent, name))
    } catch (_: Exception) {
        Toast.makeText(context, context.getString(R.string.attachment_open_failed), Toast.LENGTH_SHORT).show()
    }
}

@Composable
private fun AttachmentGallery(
    attachments: List<ChatAttachment>,
    skin: ProviderChatSkin,
    loadAttachment: AttachmentLoader,
) {
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        for (att in attachments) {
            when (att.kind) {
                "image" -> ImageAttachmentView(att, skin, loadAttachment)
                "video" -> VideoAttachmentView(att, skin, loadAttachment)
                "audio" -> AudioAttachmentView(att, skin, loadAttachment)
                else -> FileAttachmentCard(att, skin, loadAttachment)
            }
        }
    }
}

@Composable
private fun ImageAttachmentView(
    att: ChatAttachment,
    skin: ProviderChatSkin,
    loadAttachment: AttachmentLoader,
) {
    val context = LocalContext.current
    var showLightbox by rememberSaveable(att.id) { mutableStateOf(false) }
    val state by produceState<Pair<File?, Bitmap?>?>(initialValue = null, att.id) {
        val file = loadAttachment(att.id)
        val bmp = if (file != null) withContext(Dispatchers.IO) { decodeSampledBitmap(file.absolutePath, 720) } else null
        value = file to bmp
    }
    val file = state?.first
    val thumb = state?.second
    val shape = RoundedCornerShape(10.dp)
    if (thumb != null) {
        Box(
            Modifier
                .clip(shape)
                .border(1.dp, skin.cardBorder, shape)
                .clickable { showLightbox = true },
        ) {
            Image(
                bitmap = thumb.asImageBitmap(),
                contentDescription = att.name,
                contentScale = ContentScale.Crop,
                modifier = Modifier
                    .widthIn(min = 120.dp, max = 260.dp)
                    .heightIn(min = 90.dp, max = 220.dp),
            )
        }
    } else if (state == null) {
        Surface(
            modifier = Modifier.size(width = 180.dp, height = 110.dp),
            shape = shape,
            color = skin.chip,
            border = BorderStroke(1.dp, skin.chipBorder),
        ) {
            Box(contentAlignment = Alignment.Center) {
                CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp, color = skin.accentInk)
            }
        }
    } else {
        FileAttachmentCard(att, skin, loadAttachment)
    }

    if (showLightbox && file != null) {
        val fullBmp by produceState<Bitmap?>(initialValue = thumb, file.absolutePath) {
            value = withContext(Dispatchers.IO) { decodeSampledBitmap(file.absolutePath, 2048) } ?: thumb
        }
        var scale by remember { mutableFloatStateOf(1f) }
        var offset by remember { mutableStateOf(Offset.Zero) }
        Dialog(
            onDismissRequest = { showLightbox = false },
            properties = DialogProperties(usePlatformDefaultWidth = false),
        ) {
            Box(Modifier.fillMaxSize().background(Color.Black.copy(alpha = 0.96f))) {
                Box(
                    Modifier
                        .fillMaxSize()
                        .pointerInput(Unit) {
                            detectTransformGestures { _, pan, zoom, _ ->
                                val nextScale = (scale * zoom).coerceIn(1f, 4f)
                                scale = nextScale
                                offset = if (nextScale > 1f) offset + pan else Offset.Zero
                            }
                        },
                    contentAlignment = Alignment.Center,
                ) {
                    if (fullBmp != null) {
                        Image(
                            bitmap = fullBmp!!.asImageBitmap(),
                            contentDescription = att.name,
                            contentScale = ContentScale.Fit,
                            modifier = Modifier
                                .fillMaxSize()
                                .graphicsLayer {
                                    scaleX = scale
                                    scaleY = scale
                                    translationX = offset.x
                                    translationY = offset.y
                                },
                        )
                    } else {
                        Text(stringResource(R.string.attachment_load_failed), color = Color.White)
                    }
                }
                Row(
                    Modifier
                        .fillMaxWidth()
                        .align(Alignment.TopCenter)
                        .background(Color.Black.copy(alpha = 0.55f))
                        .padding(horizontal = 8.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    IconButton(onClick = { showLightbox = false }) {
                        Icon(Icons.Default.Close, stringResource(R.string.close), tint = Color.White)
                    }
                    Text(
                        att.name,
                        Modifier.weight(1f),
                        color = Color.White,
                        style = MaterialTheme.typography.titleSmall,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    IconButton(onClick = { shareAttachmentFile(context, file, att.mime, att.name) }) {
                        Icon(Icons.Default.Share, stringResource(R.string.attachment_share), tint = Color.White)
                    }
                    IconButton(onClick = { openAttachmentExternally(context, file, att.mime) }) {
                        Icon(Icons.AutoMirrored.Filled.OpenInNew, stringResource(R.string.attachment_open_external), tint = Color.White)
                    }
                }
            }
        }
    }
}

@Composable
private fun VideoAttachmentView(
    att: ChatAttachment,
    skin: ProviderChatSkin,
    loadAttachment: AttachmentLoader,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var showPlayer by rememberSaveable(att.id) { mutableStateOf(false) }
    var loading by remember(att.id) { mutableStateOf(false) }
    // Scrolling past a video only looks for a copy on this phone. At up to 50 MB, a download waits for a tap.
    var file by remember(att.id) { mutableStateOf<File?>(null) }
    LaunchedEffect(att.id) { loadAttachment.cached(att.id)?.let { file = it } }
    val frame by produceState<Bitmap?>(initialValue = null, file) {
        value = file?.let { withContext(Dispatchers.IO) { extractVideoThumbnail(it) } }
    }
    val shape = RoundedCornerShape(10.dp)

    Surface(
        onClick = {
            if (file != null) {
                showPlayer = true
            } else if (!loading) {
                loading = true
                scope.launch {
                    val loaded = loadAttachment(att.id)
                    loading = false
                    if (loaded != null) {
                        file = loaded
                        showPlayer = true
                    } else {
                        Toast.makeText(context, context.getString(R.string.attachment_load_failed), Toast.LENGTH_SHORT).show()
                    }
                }
            }
        },
        shape = shape,
        color = skin.chip,
        border = BorderStroke(1.dp, skin.chipBorder),
        modifier = Modifier.widthIn(min = 180.dp, max = 260.dp),
    ) {
        Column {
            Box(
                Modifier.fillMaxWidth().height(136.dp).background(Color.Black.copy(alpha = 0.85f)),
                contentAlignment = Alignment.Center,
            ) {
                frame?.let {
                    Image(
                        bitmap = it.asImageBitmap(),
                        contentDescription = att.name,
                        contentScale = ContentScale.Crop,
                        modifier = Modifier.fillMaxSize(),
                    )
                }
                if (loading) {
                    CircularProgressIndicator(Modifier.size(28.dp), strokeWidth = 2.5.dp, color = Color.White)
                } else {
                    Surface(shape = CircleShape, color = Color.Black.copy(alpha = 0.62f)) {
                        Icon(
                            Icons.Default.PlayArrow,
                            stringResource(R.string.attachment_play),
                            Modifier.padding(10.dp).size(26.dp),
                            tint = Color.White,
                        )
                    }
                }
            }
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 10.dp, vertical = 7.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Icon(Icons.Default.Videocam, null, Modifier.size(16.dp), tint = skin.accentInk)
                Text(
                    att.name,
                    Modifier.weight(1f),
                    style = MaterialTheme.typography.labelMedium,
                    color = skin.ink,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    AttachmentRules.formatBytes(att.size),
                    style = MaterialTheme.typography.labelSmall,
                    color = skin.inkMuted,
                )
            }
        }
    }

    file?.takeIf { showPlayer }?.let { video ->
        // Where to go on after the app was left. Until then the video starts by itself.
        var pausedAtMs by rememberSaveable { mutableIntStateOf(-1) }
        var player by remember { mutableStateOf<VideoView?>(null) }
        LifecycleEventEffect(Lifecycle.Event.ON_STOP) {
            player?.let {
                // Zero if the video is not loaded, such as right after coming back.
                pausedAtMs = it.currentPosition.takeIf { at -> at > 0 } ?: maxOf(pausedAtMs, 0)
                it.pause()
            }
        }
        Dialog(
            onDismissRequest = { showPlayer = false },
            properties = DialogProperties(usePlatformDefaultWidth = false),
        ) {
            Column(Modifier.fillMaxSize().background(Color.Black)) {
                Row(
                    Modifier.fillMaxWidth().background(Color.Black.copy(alpha = 0.85f)).padding(horizontal = 8.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    IconButton(onClick = { showPlayer = false }) {
                        Icon(Icons.Default.Close, stringResource(R.string.close), tint = Color.White)
                    }
                    Text(
                        att.name,
                        Modifier.weight(1f),
                        color = Color.White,
                        style = MaterialTheme.typography.titleSmall,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    TextButton(onClick = { openAttachmentExternally(context, video, att.mime) }) {
                        Icon(Icons.AutoMirrored.Filled.OpenInNew, null, Modifier.size(18.dp), tint = Color.White)
                        Spacer(Modifier.width(4.dp))
                        Text(stringResource(R.string.attachment_open_external), color = Color.White, style = MaterialTheme.typography.labelMedium)
                    }
                }
                Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
                    AndroidView(
                        modifier = Modifier.fillMaxWidth(),
                        factory = { ctx ->
                            VideoView(ctx).apply {
                                val controller = MediaController(ctx)
                                controller.setAnchorView(this)
                                setMediaController(controller)
                                setVideoURI(Uri.fromFile(video))
                                // Also called on return to the app, which gives the view a new surface.
                                setOnPreparedListener { if (pausedAtMs < 0) start() else seekTo(pausedAtMs) }
                                player = this
                            }
                        },
                        onRelease = { view ->
                            player = null
                            runCatching { view.stopPlayback() }
                        },
                    )
                }
            }
        }
    }
}

@Composable
private fun AudioAttachmentView(
    att: ChatAttachment,
    skin: ProviderChatSkin,
    loadAttachment: AttachmentLoader,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var cachedFile by remember(att.id) { mutableStateOf<File?>(null) }
    var loading by remember(att.id) { mutableStateOf(false) }
    var playing by remember(att.id) { mutableStateOf(false) }
    var durationMs by remember(att.id) { mutableIntStateOf(0) }
    var positionMs by remember(att.id) { mutableIntStateOf(0) }
    var player by remember(att.id) { mutableStateOf<MediaPlayer?>(null) }
    val lifecycle = LocalLifecycleOwner.current.lifecycle

    fun releasePlayer() {
        val current = player ?: return
        player = null
        playing = false
        runCatching { current.stop() }
        runCatching { current.release() }
    }

    DisposableEffect(att.id) {
        onDispose { releasePlayer() }
    }
    // An app that is not on screen should neither play on nor hold a decoder. Play carries on from the same place.
    LifecycleEventEffect(Lifecycle.Event.ON_STOP) {
        positionMs = runCatching { player?.currentPosition }.getOrNull() ?: positionMs
        releasePlayer()
    }

    LaunchedEffect(playing, player) {
        while (playing && player != null) {
            positionMs = runCatching { player?.currentPosition ?: 0 }.getOrDefault(0)
            delay(200)
        }
    }

    fun startOrToggle() {
        val current = player
        if (current != null) {
            if (current.isPlaying) {
                current.pause()
                playing = false
            } else {
                current.start()
                playing = true
            }
            return
        }
        if (loading) return
        loading = true
        scope.launch {
            val created = MediaPlayer()
            try {
                val file = cachedFile ?: loadAttachment(att.id)
                if (file == null) {
                    Toast.makeText(context, context.getString(R.string.attachment_load_failed), Toast.LENGTH_SHORT).show()
                    return@launch
                }
                cachedFile = file
                withContext(Dispatchers.IO) {
                    created.setDataSource(file.absolutePath)
                    created.prepare()
                }
                durationMs = created.duration.coerceAtLeast(0)
                // The app may have been left during the download.
                if (!lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) return@launch
                created.setOnCompletionListener {
                    playing = false
                    positionMs = 0
                    runCatching { it.seekTo(0) }
                }
                if (positionMs > 0) created.seekTo(positionMs)
                created.start()
                player = created
                playing = true
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                Toast.makeText(context, context.getString(R.string.attachment_open_failed), Toast.LENGTH_SHORT).show()
            } finally {
                loading = false
                // Not handed over, whether it failed or was scrolled away meanwhile.
                if (player !== created) created.release()
            }
        }
    }

    Surface(
        shape = RoundedCornerShape(10.dp),
        color = skin.chip,
        border = BorderStroke(1.dp, skin.chipBorder),
        modifier = Modifier.widthIn(min = 210.dp, max = 280.dp),
    ) {
        Row(
            Modifier.padding(horizontal = 8.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            IconButton(
                onClick = ::startOrToggle,
                modifier = Modifier.size(36.dp),
            ) {
                when {
                    loading -> CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp, color = skin.accentInk)
                    playing -> Icon(Icons.Default.Pause, stringResource(R.string.attachment_pause), tint = skin.accentInk)
                    else -> Icon(Icons.Default.PlayArrow, stringResource(R.string.attachment_play), tint = skin.accentInk)
                }
            }
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    Icon(Icons.Default.AudioFile, null, Modifier.size(13.dp), tint = skin.inkMuted)
                    Text(
                        att.name,
                        style = MaterialTheme.typography.labelMedium,
                        color = skin.ink,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                val progress = if (durationMs > 0) (positionMs.toFloat() / durationMs.toFloat()).coerceIn(0f, 1f) else 0f
                LinearProgressIndicator(
                    progress = { progress },
                    modifier = Modifier.fillMaxWidth().height(3.dp).clip(CircleShape),
                    color = skin.accentInk,
                    trackColor = skin.chipBorder,
                )
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                    Text(
                        if (durationMs > 0) "${formatDurationMs(positionMs)} / ${formatDurationMs(durationMs)}"
                        else AttachmentRules.formatBytes(att.size),
                        style = MaterialTheme.typography.labelSmall,
                        color = skin.inkMuted,
                    )
                    if (durationMs > 0) {
                        Text(
                            AttachmentRules.formatBytes(att.size),
                            style = MaterialTheme.typography.labelSmall,
                            color = skin.inkMuted,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun FileAttachmentCard(
    att: ChatAttachment,
    skin: ProviderChatSkin,
    loadAttachment: AttachmentLoader,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var loading by remember(att.id) { mutableStateOf(false) }
    Surface(
        onClick = {
            if (loading) return@Surface
            loading = true
            scope.launch {
                val file = loadAttachment(att.id)
                loading = false
                if (file != null) {
                    openAttachmentExternally(context, file, att.mime)
                } else {
                    Toast.makeText(context, context.getString(R.string.attachment_load_failed), Toast.LENGTH_SHORT).show()
                }
            }
        },
        shape = RoundedCornerShape(10.dp),
        color = skin.chip,
        border = BorderStroke(1.dp, skin.chipBorder),
        modifier = Modifier.widthIn(min = 180.dp, max = 280.dp),
    ) {
        Row(
            Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (loading) {
                CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp, color = skin.accentInk)
            } else {
                Icon(
                    if (att.kind == "pdf") Icons.Default.PictureAsPdf else Icons.Default.InsertDriveFile,
                    null,
                    Modifier.size(22.dp),
                    tint = skin.accentInk,
                )
            }
            Column(Modifier.weight(1f)) {
                Text(
                    att.name,
                    style = MaterialTheme.typography.labelMedium,
                    color = skin.ink,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    AttachmentRules.formatBytes(att.size),
                    style = MaterialTheme.typography.labelSmall,
                    color = skin.inkMuted,
                )
            }
            Icon(
                Icons.AutoMirrored.Filled.OpenInNew,
                stringResource(R.string.attachment_open_external),
                Modifier.size(16.dp),
                tint = skin.inkMuted,
            )
        }
    }
}

// ChatGPT and Antigravity both call a reasoning step a "Thought"; Claude calls it "Thinking".
@Composable
private fun thoughtLabel(provider: Provider) =
    if (provider == Provider.Codex) stringResource(R.string.reasoning_antigravity) else reasoningLabel(provider)

/** What a step shows once opened. Empty steps cannot be opened. */
@Composable
private fun StepBody(item: ChatItem, heading: String?, detail: ToolDetails = remember(item) { ToolCallRules.details(item) }) {
    item.toolName?.takeIf { it != heading }?.let { Text(it, fontWeight = FontWeight.SemiBold) }
    detail.summary?.takeIf { it != heading }?.let { Text(it, style = MaterialTheme.typography.bodyMedium) }
    detail.command?.let { CodeBlock(it) }
    ToolOperands(detail)
    item.cwd?.let { Text(it, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant) }
    if (item.text.isNotBlank() && item.text != detail.output && item.text != detail.summary)
        MarkdownText(item.text, style = MaterialTheme.typography.bodyMedium)
    if (detail.output.isNotBlank()) {
        if (item.kind == "reasoning") MarkdownText(detail.output, style = MaterialTheme.typography.bodyMedium)
        else OutputBlock(detail.output)
    }
    detail.durationSeconds?.let { Text(stringResource(R.string.tool_duration, it), style = MaterialTheme.typography.labelSmall) }
    item.metadata?.let { RawDetails(it) }
}

@Composable
private fun ToolOperands(detail: ToolDetails) {
    listOfNotNull(detail.location, detail.query, detail.pattern, detail.url).distinct().forEach { CodeBlock(it) }
}

private val ChatItem.hasStepBody get() = text.isNotEmpty() || command != null || cwd != null || metadata != null

@Composable
private fun Chevron(expanded: Boolean, tint: Color) {
    Icon(if (expanded) Icons.Default.KeyboardArrowDown else Icons.AutoMirrored.Filled.KeyboardArrowRight, null, Modifier.size(18.dp), tint = tint)
}

/** A spinner while the step runs, otherwise a status word. Failures are tinted. */
@Composable
private fun StepStatus(status: String?, skin: ProviderChatSkin, isWorking: Boolean, spinner: Boolean = true) {
    if (isRunningStatus(status)) {
        if (isWorking && spinner) CircularProgressIndicator(Modifier.padding(horizontal = 2.dp).size(12.dp), strokeWidth = 1.5.dp, color = skin.inkMuted)
    } else statusLabel(status)?.let {
        Text(it, style = MaterialTheme.typography.labelMedium, maxLines = 1,
            color = if (status?.lowercase() in failedStatuses) MaterialTheme.colorScheme.error else skin.inkMuted)
    }
}

private val failedStatuses = setOf("failed", "error")
private val completedStatuses = setOf("completed", "done", "success")

/** Body of an opened inline step: indented behind a hairline, as ChatGPT sets a thought. */
@Composable
private fun InlineBody(skin: ProviderChatSkin, content: @Composable ColumnScope.() -> Unit) {
    val rule = skin.divider
    CompositionLocalProvider(LocalContentColor provides skin.inkMuted) {
        Column(Modifier.fillMaxWidth().drawBehind { drawRect(rule, size = Size(2.dp.toPx(), size.height)) }.padding(start = 14.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp), content = content)
    }
}

/** An outlined Antigravity step: pulse dot, title, detail, status, and the body below a rule once opened. */
@Composable
private fun StepCard(
    skin: ProviderChatSkin, title: String, detail: String?, status: String?, expanded: Boolean?, onToggle: () -> Unit,
    isWorking: Boolean, monoDetail: Boolean = false, body: @Composable ColumnScope.() -> Unit,
) {
    Surface(onClick = onToggle, enabled = expanded != null, modifier = Modifier.fillMaxWidth(), shape = skin.cardShape, color = skin.card,
        contentColor = skin.ink, border = BorderStroke(1.dp, skin.cardBorder)) {
        Column {
            Row(Modifier.padding(start = 10.dp, end = 10.dp, top = 10.dp, bottom = 10.dp), verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                PulseDot(when (status?.lowercase()) {
                    in failedStatuses -> MaterialTheme.colorScheme.error
                    else -> skin.pulse
                }, active = isWorking && isRunningStatus(status))
                Text(title, style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold, maxLines = 1,
                    overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
                Text(detail.orEmpty(), Modifier.weight(1f), color = skin.inkMuted, maxLines = 1, overflow = TextOverflow.Ellipsis,
                    style = MaterialTheme.typography.labelMedium, fontFamily = if (monoDetail) FontFamily.Monospace else null)
                StepStatus(status, skin, isWorking, spinner = false)
                if (expanded != null) Chevron(expanded, skin.inkMuted)
            }
            if (expanded == true) {
                HorizontalDivider(color = skin.cardBorder)
                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp), content = body)
            }
        }
    }
}

/**
 * A Claude Code step: a dot, `Tool(argument)`, and the result hung beneath on an
 * elbow. The dot is terracotta until the tool returns, then green or red.
 */
@Composable
private fun TreeStep(
    skin: ProviderChatSkin, tool: String, argument: String?, status: String?, result: String?, expanded: Boolean?,
    onToggle: () -> Unit, isWorking: Boolean, body: @Composable ColumnScope.() -> Unit,
) {
    val failed = status?.lowercase() in failedStatuses
    val dot = when {
        failed -> MaterialTheme.colorScheme.error
        status?.lowercase() in completedStatuses -> skin.success
        else -> skin.accent
    }
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(8.dp)).clickable(enabled = expanded != null, onClick = onToggle)
            .padding(vertical = 5.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                PulseDot(dot, active = isWorking && isRunningStatus(status), Modifier.padding(top = 3.dp))
                Text(buildAnnotatedString {
                    withStyle(SpanStyle(fontWeight = FontWeight.Bold)) { append(tool) }
                    if (!argument.isNullOrEmpty()) withStyle(SpanStyle(color = skin.inkMuted)) { append("($argument)") }
                }, Modifier.weight(1f), fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodyMedium,
                    maxLines = if (expanded == true) Int.MAX_VALUE else 2, overflow = TextOverflow.Ellipsis)
            }
            if (!result.isNullOrEmpty()) Row(Modifier.padding(start = 5.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                TreeElbow(skin.inkMuted)
                Text(result, Modifier.weight(1f), color = if (failed) MaterialTheme.colorScheme.error else skin.inkMuted,
                    fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
        }
        if (expanded == true) Column(Modifier.fillMaxWidth().padding(start = 25.dp), verticalArrangement = Arrangement.spacedBy(6.dp), content = body)
    }
}

/** Keep the failure visible even before opening a collapsed tool call. */
@Composable
private fun treeResult(status: String?, output: String, isWorking: Boolean): String? {
    if (isRunningStatus(status)) return if (isWorking) statusLabel(status) else null
    if (status?.lowercase() in failedStatuses) {
        return remember(output) { output.lineSequence().lastOrNull { it.isNotBlank() }?.trim() } ?: statusLabel(status)
    }
    val (line, more) = remember(output) { ToolCallRules.firstLine(output) } ?: return statusLabel(status)
    return if (more > 0) "$line  … +$more" else line
}

@Composable
private fun ReasoningStep(item: ChatItem, skin: ProviderChatSkin, isWorking: Boolean) {
    var open by rememberSaveable(item.id) { mutableStateOf(false) }
    val label = thoughtLabel(skin.provider)
    val detail = item.title?.takeIf { it !in genericReasoningTitles }
    val expanded = open.takeIf { item.text.isNotEmpty() || item.metadata != null }
    val body: @Composable ColumnScope.() -> Unit = { StepBody(item, label) }
    when (skin.stepStyle) {
        StepStyle.Inline -> Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(Modifier.clip(RoundedCornerShape(8.dp)).clickable(enabled = expanded != null) { open = !open }.padding(vertical = 7.dp),
                verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Text(label, color = skin.inkMuted, style = MaterialTheme.typography.bodyMedium)
                detail?.let {
                    Text(it, Modifier.weight(1f, fill = false), color = skin.inkMuted.copy(alpha = .75f), maxLines = 1,
                        overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodyMedium)
                }
                StepStatus(item.status.takeIf { isRunningStatus(it) }, skin, isWorking)
                if (expanded != null) Chevron(expanded, skin.inkMuted)
            }
            if (expanded == true) InlineBody(skin, body)
        }
        // Claude: a warm card with a terracotta bar down its left edge.
        StepStyle.Tree -> Surface(onClick = { open = !open }, enabled = expanded != null, modifier = Modifier.fillMaxWidth(),
            shape = skin.cardShape, color = skin.card, contentColor = skin.ink, border = BorderStroke(1.dp, skin.cardBorder)) {
            val bar = skin.accent
            Column(Modifier.drawBehind { drawRect(bar, size = Size(2.dp.toPx(), size.height)) }
                .padding(start = 14.dp, end = 10.dp, top = 9.dp, bottom = 9.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(7.dp)) {
                    ProviderEmblem(skin.provider, size = 13.dp, dark = skin.dark)
                    Text(label, color = skin.accentInk, style = MaterialTheme.typography.labelLarge, fontFamily = skin.titleFont)
                    Text(detail.orEmpty(), Modifier.weight(1f), color = skin.inkMuted, maxLines = 1, overflow = TextOverflow.Ellipsis,
                        style = MaterialTheme.typography.labelMedium)
                    StepStatus(item.status.takeIf { isRunningStatus(it) }, skin, isWorking)
                    if (expanded != null) Chevron(expanded, skin.inkMuted)
                }
                if (expanded == true) CompositionLocalProvider(LocalContentColor provides skin.inkMuted) { body() }
            }
        }
        StepStyle.Card -> StepCard(skin, label, detail, item.status.takeIf { isRunningStatus(it) }, expanded, { open = !open }, isWorking, body = body)
    }
}

@Composable
private fun ToolStep(item: ChatItem, skin: ProviderChatSkin, isWorking: Boolean) {
    val name = item.title?.takeIf(String::isNotBlank) ?: ToolCallRules.toolName(item)
        ?: stringResource(if (item.kind == "subagent") R.string.subagent else R.string.tool_call)
    // Claude reports an edit as a tool call. It reads as the change it made, like any other provider's diff.
    val patch = remember(item) { ToolCallRules.itemDiff(item) }
    val details = remember(item) { ToolCallRules.details(item) }
    if (patch != null && details.output.isBlank() && details.durationSeconds == null) {
        ChangeBlock(patch, name, item.status, skin, isWorking, treeVerb = if (item.toolName == "Write") "Write" else "Update")
        return
    }
    var open by rememberSaveable(item.id) { mutableStateOf(false) }
    val argument = remember(item) { ToolCallRules.argument(details.command, item.metadata) }
    val expanded = open.takeIf { item.hasStepBody }
    val body: @Composable ColumnScope.() -> Unit = {
        patch?.let { ChangeBlock(it, name, item.status, skin, isWorking) }
        StepBody(item, name, details)
    }
    when (skin.stepStyle) {
        StepStyle.Inline -> Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(Modifier.fillMaxWidth().clip(RoundedCornerShape(8.dp)).clickable(enabled = expanded != null) { open = !open }
                .padding(vertical = 7.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(7.dp)) {
                Text(stringResource(R.string.history_called), color = skin.inkMuted, style = MaterialTheme.typography.bodyMedium)
                Text(name, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodyMedium, maxLines = 1,
                    overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
                Text(argument.orEmpty(), Modifier.weight(1f), color = skin.inkMuted, fontFamily = FontFamily.Monospace,
                    style = MaterialTheme.typography.bodySmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
                StepStatus(item.status, skin, isWorking)
                if (expanded != null) Chevron(expanded, skin.inkMuted)
            }
            if (expanded == true) InlineBody(skin, body)
        }
        StepStyle.Tree -> TreeStep(skin, name, argument, item.status, treeResult(item.status, details.output, isWorking), expanded, { open = !open }, isWorking, body)
        StepStyle.Card -> StepCard(skin, name, argument, item.status, expanded, { open = !open }, isWorking, body = body)
    }
}

@Composable
private fun CommandStep(item: ChatItem, skin: ProviderChatSkin, isWorking: Boolean) {
    val details = remember(item) { ToolCallRules.details(item) }
    val command = details.command ?: item.title ?: stringResource(R.string.command)
    val body: @Composable ColumnScope.() -> Unit = {
        if (item.status?.lowercase() in setOf("pending", "proposed", "needs_approval", "waiting_for_approval", "awaiting_approval")) {
            ProposedCommandCard(command, skin)
        } else {
            Terminal(command, item.cwd, details.output, skin, ran = !isRunningStatus(item.status) &&
                (item.status?.lowercase() in completedStatuses || details.output.isNotEmpty()))
        }
        details.summary?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
        ToolOperands(details)
        details.durationSeconds?.let { Text(stringResource(R.string.tool_duration, it), style = MaterialTheme.typography.labelSmall) }
    }
    // Codex shows what it ran in place; the others fold it into a step that opens to the same block.
    if (skin.stepStyle == StepStyle.Inline) {
        Column(content = body)
        return
    }
    var open by rememberSaveable(item.id) { mutableStateOf(false) }
    val line = remember(command) { command.lineSequence().firstOrNull { it.isNotBlank() }?.trim() ?: command }
    if (skin.stepStyle == StepStyle.Tree) {
        TreeStep(skin, "Bash", line, item.status, treeResult(item.status, details.output, isWorking), open, { open = !open }, isWorking, body)
    } else StepCard(skin, stringResource(R.string.command), line, item.status, open, { open = !open }, isWorking, monoDetail = true, body = body)
}

@Composable
private fun ChangeStep(item: ChatItem, skin: ProviderChatSkin, isWorking: Boolean) {
    val detail = remember(item) { ToolCallRules.details(item) }
    val diff = remember(item) { ToolCallRules.itemDiff(item) }
    val title = item.title ?: stringResource(if (item.kind == "file_change") R.string.file_change else R.string.diff)
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        detail.summary?.takeIf { it != title }?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
        ToolOperands(detail)
        if (diff != null) ChangeBlock(diff, title, item.status, skin, isWorking) else Text(title, style = MaterialTheme.typography.labelLarge)
        detail.output.takeIf { it.isNotBlank() && it != diff }?.let { OutputBlock(it) }
        detail.durationSeconds?.let { Text(stringResource(R.string.tool_duration, it), style = MaterialTheme.typography.labelSmall) }
    }
}

/** A change in the active skin's form. [treeVerb] is Claude Code's word for it: "Update" for an edit, "Write" for a new file. */
@Composable
private fun ChangeBlock(diff: String, title: String, status: String?, skin: ProviderChatSkin, isWorking: Boolean, treeVerb: String = "Update") {
    when (skin.stepStyle) {
        StepStyle.Inline -> ChatCard(skin) { DiffView(diff, title, verb = stringResource(R.string.history_edited)) }
        StepStyle.Tree -> {
            val summary = remember(diff) { DiffRules.summarize(diff) }
            val file = when (summary.files.size) {
                0 -> title
                1 -> ToolCallRules.shortPath(summary.files[0])
                else -> stringResource(R.string.diff_files, summary.files.size)
            }
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                TreeStep(skin, treeVerb, file, status ?: "completed", "+${summary.added} −${summary.removed}", null, {}, isWorking) {}
                Box(Modifier.padding(start = 25.dp)) { ChatCard(skin) { DiffView(diff, title) } }
            }
        }
        StepStyle.Card -> ChatCard(skin) { DiffView(diff, title) }
    }
}

/** Harness metadata is for debugging, so it stays behind a "Raw" toggle. */
@Composable
private fun RawDetails(metadata: JsonElement) {
    var shown by rememberSaveable { mutableStateOf(false) }
    TextButton(onClick = { shown = !shown }, contentPadding = PaddingValues(horizontal = 8.dp),
        colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.onSurfaceVariant)) {
        Text(stringResource(if (shown) R.string.raw_hide else R.string.raw_show), style = MaterialTheme.typography.labelMedium)
    }
    if (shown) FencedCode("json", remember(metadata) { PrettyJson.encodeToString(JsonElement.serializer(), metadata) })
}

@Composable
private fun PlanContent(title: String, steps: List<PlanStep>, skin: ProviderChatSkin, isWorking: Boolean) {
    val done = steps.count { it.status.lowercase() in completedStatuses }
    var expanded by rememberSaveable { mutableStateOf(false) }
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Text(title, Modifier.weight(1f), style = MaterialTheme.typography.titleSmall, fontFamily = skin.titleFont)
        if (done > 2) Surface(onClick = { expanded = !expanded }, color = skin.chip, contentColor = skin.ink,
            border = BorderStroke(1.dp, skin.chipBorder), shape = CircleShape) {
            Row(Modifier.padding(horizontal = 10.dp, vertical = 5.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(stringResource(R.string.plan_done, done, steps.size), style = MaterialTheme.typography.labelMedium)
                Chevron(expanded, skin.inkMuted)
            }
        }
    }
    steps.forEachIndexed { index, step ->
        if (done <= 2 || expanded || step.status.lowercase() !in completedStatuses) PlanRow(index + 1, step, skin, isWorking)
    }
}

@Composable
private fun PlanRow(number: Int, step: PlanStep, skin: ProviderChatSkin, isWorking: Boolean) {
    val done = step.status.lowercase() in completedStatuses
    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        // Marker and number sit in fixed-width slots so every step text starts on the same column.
        Box(Modifier.padding(top = 2.dp).size(18.dp), contentAlignment = Alignment.Center) {
            when {
                done -> Icon(Icons.Default.Check, stringResource(R.string.status_done), Modifier.size(16.dp), tint = skin.accentInk)
                isWorking && isRunningStatus(step.status) -> CircularProgressIndicator(Modifier.size(13.dp), strokeWidth = 1.5.dp, color = skin.accentInk)
                else -> Box(Modifier.size(9.dp).border(1.5.dp, skin.inkMuted, CircleShape))
            }
        }
        Text("$number.", Modifier.width(26.dp), textAlign = TextAlign.End, style = MaterialTheme.typography.bodyMedium, color = skin.inkMuted)
        Text(step.step, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium,
            color = if (done) skin.inkMuted else LocalContentColor.current,
            textDecoration = if (done) TextDecoration.LineThrough else null)
    }
}

@Composable
private fun ChatCard(skin: ProviderChatSkin, content: @Composable ColumnScope.() -> Unit) {
    Surface(Modifier.fillMaxWidth(), shape = skin.cardShape, color = skin.card, contentColor = skin.ink,
        border = BorderStroke(1.dp, skin.cardBorder)) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp), content = content)
    }
}

@Composable
internal fun ProposedCommandCard(command: String, skin: ProviderChatSkin?) {
    Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.medium, color = amber().copy(alpha = .08f),
        border = BorderStroke(1.dp, amber().copy(alpha = .45f)), contentColor = skin?.ink ?: MaterialTheme.colorScheme.onSurface) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(stringResource(R.string.proposed_command), Modifier.weight(1f), color = amber(),
                    style = MaterialTheme.typography.labelLarge)
                CopyButton(command, compact = true)
            }
            CodeBlock(command, wrap = true)
        }
    }
}

@Composable
private fun Terminal(command: String, cwd: String?, output: String, skin: ProviderChatSkin?, ran: Boolean) {
    val muted = skin?.codeMuted ?: Color(0xFFA1A1AA)
    val rule = skin?.let { active -> active.codeBorder.takeIf { it != active.code } ?: active.codeHeader } ?: Color(0xFF3F3F46)
    Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.medium, color = skin?.code ?: Color(0xFF18181B),
        contentColor = skin?.codeInk ?: Color(0xFFF4F4F5), border = BorderStroke(1.dp, skin?.codeBorder ?: Color(0xFF3F3F46))) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(5.dp)) {
            cwd?.let { Text(it, color = muted, style = MaterialTheme.typography.labelSmall) }
            // A one-line command centres on the copy button; a longer one keeps the button at its first line.
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = if ('\n' in command.trim()) Alignment.Top else Alignment.CenterVertically) {
                if (skin?.stepStyle == StepStyle.Inline && ran) Text(stringResource(R.string.history_ran), color = muted, fontFamily = FontFamily.Monospace,
                    style = MaterialTheme.typography.bodySmall, fontWeight = FontWeight.SemiBold)
                CodeBlock(command, Modifier.weight(1f))
                CopyButton(command, color = muted, compact = true)
            }
            if (output.isNotEmpty()) {
                HorizontalDivider(color = rule)
                OutputBlock(output, muted)
            }
        }
    }
}

@Composable
internal fun DiffFileChips(files: List<Pair<String?, String>>, selected: Int, onSelect: (Int) -> Unit) {
    if (files.size <= 1) return
    Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        files.forEachIndexed { index, (path, _) ->
            FilterChip(selected = index == selected, onClick = { onSelect(index) }, label = {
                Text(path?.let(ToolCallRules::shortPath) ?: stringResource(R.string.diff_file_n, index + 1),
                    Modifier.widthIn(max = 220.dp), maxLines = 1, overflow = TextOverflow.Ellipsis)
            })
        }
    }
}

@Composable
internal fun DiffView(diff: String, title: String? = null, verb: String? = null, wrapOverride: Boolean? = null) {
    val files = remember(diff, title) { DiffRules.files(diff, title) }
    var selected by remember(files) { mutableIntStateOf(0) }
    var wrap by rememberSaveable { mutableStateOf(true) }
    val (path, patch) = files[selected]
    val summary = remember(patch) { DiffRules.summarize(patch) }
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            verb?.let { Text(it, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.labelLarge) }
            Text(path ?: stringResource(R.string.diff), Modifier.weight(1f), style = MaterialTheme.typography.labelLarge,
                fontWeight = FontWeight.SemiBold, maxLines = 2, overflow = TextOverflow.Ellipsis)
            DiffCount(summary)
            CopyButton(patch, compact = true)
        }
        if (wrapOverride == null) Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            WrapToggle(wrap) { wrap = !wrap }
            DiffFileChips(files, selected) { selected = it }
        }
        key(selected) { DiffText(patch, summary, wrapOverride ?: wrap) }
    }
}

@Composable
private fun additionInk() = if (isSystemInDarkTheme()) Color(0xFF4ADE80) else Color(0xFF16A34A)

@Composable
internal fun DiffCount(summary: DiffSummary) {
    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        Text("+${summary.added}", color = additionInk(), fontFamily = FontFamily.Monospace,
            style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold)
        Text("−${summary.removed}", color = MaterialTheme.colorScheme.error, fontFamily = FontFamily.Monospace,
            style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold)
    }
}

@Composable
private fun DiffText(diff: String, summary: DiffSummary, wrap: Boolean) {
    val plus = additionInk()
    val minus = MaterialTheme.colorScheme.error
    val meta = MaterialTheme.colorScheme.secondary
    val plusWash = plus.copy(alpha = .12f)
    val minusWash = minus.copy(alpha = .12f)
    val lines = remember(diff) { diff.split('\n') }
    // A trailing newline is not a line to fold away.
    val hidden = remember(diff) { DiffRules.hidden(diff.trimEnd('\n').count { it == '\n' } + 1) }
    var all by rememberSaveable { mutableStateOf(false) }
    val shown = if (all || hidden == 0) lines.size else DiffRules.FOLD_LINES
    val rendered = remember(diff, shown, plus, minus, meta) {
        buildAnnotatedString {
            for (index in 0 until shown) {
                val line = lines[index]
                if (index > 0) append('\n')
                when (summary.kinds.getOrNull(index)) {
                    // File headers and hunk markers are structure, not changes.
                    DiffLine.Header, DiffLine.Hunk -> withStyle(SpanStyle(color = meta, fontWeight = FontWeight.SemiBold)) { append(line) }
                    DiffLine.Added -> withStyle(SpanStyle(color = plus, background = plusWash)) { append(line) }
                    DiffLine.Removed -> withStyle(SpanStyle(color = minus, background = minusWash)) { append(line) }
                    else -> append(line)
                }
            }
        }
    }
    Column {
        SelectionContainer {
            Text(rendered, if (wrap) Modifier.fillMaxWidth() else Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall, softWrap = wrap)
        }
        if (hidden > 0) TextButton(onClick = { all = !all }, modifier = Modifier.heightIn(min = 32.dp),
            contentPadding = PaddingValues(horizontal = 6.dp),
            colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.onSurfaceVariant)) {
            Text(if (all) stringResource(R.string.diff_fold_less) else stringResource(R.string.diff_fold_more, hidden),
                style = MaterialTheme.typography.labelMedium)
            Icon(if (all) Icons.Default.KeyboardArrowUp else Icons.Default.KeyboardArrowDown, null, Modifier.size(16.dp))
        }
    }
}
