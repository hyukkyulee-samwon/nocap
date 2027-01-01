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
import android.util.Base64
import android.util.LruCache
import android.widget.MediaController
import android.widget.Toast
import android.widget.VideoView
import androidx.annotation.StringRes
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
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
import androidx.compose.material.icons.automirrored.filled.InsertDriveFile
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PictureAsPdf
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Share
import androidx.compose.material.icons.filled.Videocam
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.outlined.BrokenImage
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
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.IntSize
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
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.util.Locale
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

private val PrettyJson = Json { prettyPrint = true }

// Titles every harness gives a reasoning item. Only a real summary is worth showing beside the label.
private val genericReasoningTitles = setOf("Thinking", "Reasoning", "Thought")

/** Picks between the app's two languages, for the few labels written beside their code instead of in strings.xml. */
@Composable
internal fun speaksKorean(): Boolean = LocalConfiguration.current.locales[0]?.language == "ko"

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
    externalWorking: Boolean = false, live: Boolean = true,
    loadAttachment: AttachmentLoader = AttachmentLoader.None,
    nativePreview: Boolean = false, archiveId: String? = null, privateMode: Boolean = false,
) {
    // Bookkeeping items the Mac publishes for its own use would draw as empty cards.
    val rowMemory = remember { RowMemory() }
    val rows = remember(snapshot?.items, snapshot?.pendingApprovals, privateMode) {
        val pending = snapshot?.pendingApprovals.orEmpty()
        rowMemory.settle(MobileTranscript.rows(snapshot?.items.orEmpty().filter(TranscriptRules::visible).map { item ->
            val waiting = item.kind in stepKinds && pending.any { request ->
                request.itemId == item.id || (request.itemId == null && request.command != null &&
                    request.command == item.command && request.turnId == item.turnId && item.status !in completedStatuses)
            }
            val status = if (waiting) "pending" else StepRules.statusOf(item)
            if (status == item.status) item else item.copy(status = status)
        }, privateMode))
    }
    val latestTurnId = remember(snapshot?.items) { snapshot?.items?.lastOrNull { it.turnId != null }?.turnId }
    val activeTurnId = if (externalWorking) latestTurnId else snapshot?.thread?.activeTurnId
    val threadStatus = snapshot?.thread?.status?.lowercase().orEmpty()
    val threadWorking = (activeTurnId != null && threadStatus !in setOf("idle", "error")) ||
        threadStatus in setOf("running", "in_progress", "inprogress", "stopping", "starting", "initializing")
    // Offline the turn goes on, as far as this phone knows. It only stops moving.
    val turnOpen = threadWorking || externalWorking
    val isWorking = live && turnOpen
    val planTurnId = if (isWorking) activeTurnId ?: latestTurnId else latestTurnId
    val fallbackPlan = remember(snapshot?.latestPlan, rows, planTurnId, nativePreview) {
        fallbackPlanSteps(snapshot?.latestPlan.orEmpty(), rows, planTurnId, nativePreview)
    }
    val streamingReply = StreamingReply(
        active = isWorking && (activeTurnId != null || snapshot?.thread?.status in setOf("running", "needs_approval", "stopping")),
        turnId = activeTurnId,
    )
    val endMemory = remember { TurnEndMemory() }
    val turnEnds = remember(rows, turnOpen, activeTurnId) {
        endMemory.settle(rows, turnOpen, activeTurnId).filterValues { it.files.isNotEmpty() }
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
    val footer = rows.size + rows.sumOf { if (it.first().id in expandedGroups && MobileTranscript.isGroup(it)) it.size else 0 } +
        turnEnds.size + if (fallbackPlan.isNotEmpty()) 1 else 0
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
    // What nocap answers by itself does not end the turn it was asked in.
    val lastPrompt = rows.indexOfLast { it.first().isFromUser && !it.first().isLocal }
    val newestRow = rows.indexOfLast { !it.first().isLocal }
    // A key of the follow below, so a viewport shrunk by the keyboard (or a collapsing banner) scrolls back to the newest lines.
    val viewport by remember { derivedStateOf { list.layoutInfo.viewportSize.height } }
    LaunchedEffect(rows.size, rows.lastOrNull(), turnEnds.size, isWorking, following, viewport) {
        // Anchor the small footer so even a single, screen-tall streaming
        // message follows to its final line. A forward list leaves history
        // stationary as text is appended below the reader.
        if (following && !list.isScrollInProgress) list.requestScrollToItem(footer)
    }
    val awayFromEnd by remember { derivedStateOf { list.canScrollForward } }
    Box(modifier.fillMaxWidth()) {
        val imageScope = if (privateMode) null else if (nativePreview) archiveId?.let { "${skin.provider.name.lowercase()}.$it" }
            else snapshot?.thread?.threadId?.let { "live.$it" }
        CompositionLocalProvider(LocalChatSkin provides skin, LocalChatFolder provides snapshot?.thread?.cwd,
            LocalPreviewScope provides imageScope, LocalContentColor provides skin.ink) {
            LazyColumn(Modifier.fillMaxSize(), state = list,
                contentPadding = PaddingValues(horizontal = 16.dp, vertical = 14.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp)) {
                rows.forEachIndexed { index, steps ->
                    val first = steps.first()
                    val id = first.id
                    // MobileTranscript only combines items from the same turn.
                    val stepOpen = turnOpen && StepRules.inTurn(first.turnId, activeTurnId, afterPrompt = index > lastPrompt)
                    val stepWorking = live && stepOpen
                    val expanded = id in expandedGroups && MobileTranscript.isGroup(steps)
                    val rowType = if (first.isFromUser) "user" else if (MobileTranscript.isGroup(steps)) "steps" else first.kind
                    item(key = "row:$id", contentType = rowType) {
                        ChatRow(steps, skin, opensReply = index == 0 || rows[index - 1].last().isFromUser,
                            expanded = expanded, isWorking = stepWorking, turnOpen = stepOpen, newest = index == newestRow,
                            streamingReply = streamingReply, loadAttachment = loadAttachment) {
                            if (!expanded) following = false
                            expandedGroups = ArrayList(expandedGroups).apply { if (expanded) remove(id) else add(id) }
                        }
                    }
                    if (expanded) items(steps, key = { "step:${it.id}" }, contentType = { "step:${it.kind}" }) { step ->
                        Column(Modifier.fillMaxWidth().padding(start = 12.dp)) {
                            ChatItemBody(step, skin, stepWorking, streamingReply, loadAttachment)
                        }
                    }
                    // Exactly one list item for each entry, because that is how the footer's index counts them.
                    turnEnds[index]?.let { end ->
                        item(key = "end:$id", contentType = "end") {
                            TurnChangedFilesCard(end.files, skin) { following = false }
                        }
                    }
                }
                if (fallbackPlan.isNotEmpty()) {
                    item(key = "fallback:plan") {
                        var open by rememberSaveable(planTurnId) { mutableStateOf(false) }
                        Column {
                            Row(Modifier.fillMaxWidth().openable(open, speaksKorean()) { open = !open }.heightIn(min = 44.dp),
                                verticalAlignment = Alignment.CenterVertically) {
                                Text(stringResource(R.string.plan), Modifier.weight(1f), style = MaterialTheme.typography.labelLarge, color = skin.inkMuted)
                                Chevron(open, skin.inkMuted)
                            }
                            if (open) PlanContent(stringResource(R.string.plan), fallbackPlan, skin, isWorking)
                        }
                    }
                }
                item(key = 0) { Spacer(Modifier.height(1.dp)) }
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

internal val ChatItem.isFromUser get() = kind == "message" && role == "user"

/** A command such as `/usage` that nocap answers by itself, or its answer. The agent never sees them. */
internal val ChatItem.isLocal get() = id.startsWith("local:")

/** Native transcripts keep the last plan even after a later turn has started. */
internal fun fallbackPlanSteps(plan: List<PlanStep>, rows: List<List<ChatItem>>, turnId: String?, nativePreview: Boolean): List<PlanStep> =
    plan.takeUnless { rows.any { group ->
        group.any { it.kind == "plan" && it.planSteps.isNotEmpty() && (it.turnId == turnId || (nativePreview && it.planSteps == plan)) }
    } }.orEmpty()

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

/** Remembers how each finished turn ended, so a reply streaming below does not read every diff above it again. */
private class TurnEndMemory {
    private var turns: Map<String, Pair<List<ChatItem?>, TurnEnd>> = emptyMap()

    fun settle(rows: List<List<ChatItem>>, isWorking: Boolean, activeTurnId: String?): Map<Int, TurnEnd> {
        val next = HashMap<String, Pair<List<ChatItem?>, TurnEnd>>()
        val settled = TurnChangedFilesRules.byCompletedTurnEndRow(rows, isWorking, activeTurnId) { prompt, items ->
            val id = items.first().id
            val read = listOf(prompt) + items
            val turn = turns[id]?.takeIf { it.first == read } ?: (read to TurnChangedFilesRules.endOf(prompt, items))
            next[id] = turn
            turn.second
        }
        turns = next
        return settled
    }
}

/** What closes a finished turn: how long its steps took, or null if it had none, and the files it changed. */
internal data class TurnEnd(val seconds: Long?, val files: List<TurnChangedFile>)

/** A file one turn changed, with all of that turn's edits to it added up. */
internal data class TurnChangedFile(
    val path: String, val shortPath: String, val additions: Int, val deletions: Int, val diff: String,
)

/** Works out which files each finished turn changed, for the card that closes it. */
internal object TurnChangedFilesRules {
    // Titles a harness gives a change without naming its file.
    private val genericTitles = setOf("file", "files", "file change", "file changes", "change", "changes", "diff", "edit", "update",
        "write", "patch", "apply_patch", "변경", "수정", "편집")
    private val leadingVerb = Regex("""^(?:edit|updat|writ|wrote|creat|add|delet|remov|modif|patch|renam)\p{L}*:?\s+""",
        RegexOption.IGNORE_CASE)
    private val extension = Regex("""\.\p{Alnum}{1,10}$""")
    private val diffOpenings = listOf("diff --git ", "--- ", "+++ ", "@@ ")

    private class Edit(val path: String, val diff: String) {
        private val summary by lazy { DiffRules.summarize(diff) }
        val added get() = summary.added
        val removed get() = summary.removed
        /** The changed lines that tell one edit from another. Blank lines and lone braces turn up in any of them. */
        val telling by lazy {
            diff.split('\n').filterIndexed { index, line ->
                val kind = summary.kinds.getOrNull(index)
                (kind == DiffLine.Added || kind == DiffLine.Removed) && line.any(Char::isLetterOrDigit)
            }
        }
    }

    /** [prompt] is the message that started it. */
    private class Turn(var id: String?, val prompt: ChatItem?) {
        val items = ArrayList<ChatItem>()
        var end = 0
    }

    fun endOf(prompt: ChatItem?, items: List<ChatItem>) = TurnEnd(workedSeconds(prompt, items), extractFromItems(items))

    /**
     * From the user's message to the agent's last word. Nothing tells when a stopped turn ended, and a restored chat can come
     * without times of its own.
     */
    private fun workedSeconds(prompt: ChatItem?, items: List<ChatItem>): Long? {
        val end = items.last()
        if (prompt == null || end.kind != "message" || unsuccessfulStatusRes(end.status) != null || items.none(StepRules::isStep)) return null
        val began = GroupingText.millis(prompt.timestamp)
        val took = GroupingText.millis(end.timestamp) - began
        return if (began > 0 && took >= 2_000) (took + 500) / 1_000 else null
    }

    /** The files changed by [items], one turn's worth, in the order the turn first touched them. */
    fun extractFromItems(items: List<ChatItem>): List<TurnChangedFile> {
        val changes = items.filter(ChangeRules::isChange).flatMap { item -> edits(item).map { item.kind to it } }
        val wholes = changes.filter { it.first == "diff" }.map { it.second }
        val steps = changes.filter { it.first != "diff" }.map { it.second }
        // A harness can send the whole turn as one more diff. On top of the edits it sums up, it would count their lines twice.
        val summedUp = wholes.isNotEmpty() && steps.isNotEmpty() && run {
            val counted = steps.flatMapTo(HashSet()) { it.telling }
            val lines = wholes.flatMap { it.telling }
            lines.isNotEmpty() && lines.count { it in counted } * 2 >= lines.size
        }
        val replaced = steps.filterTo(HashSet()) { step ->
            (summedUp || step.diff.isBlank()) && wholes.any { sameFile(it.path, step.path) }
        }
        return changes.map { it.second }.filter { it !in replaced }.groupBy { it.path }.map { (path, edits) ->
            TurnChangedFile(path, ToolCallRules.shortPath(path), edits.sumOf { it.added }, edits.sumOf { it.removed },
                edits.map { it.diff }.filter(String::isNotBlank).joinToString("\n"))
        }
    }

    /**
     * How each finished turn ended, by the index of the turn's last row. A turn that ran no step and changed nothing has
     * no entry, and neither has the one still running.
     */
    fun byCompletedTurnEndRow(
        rows: List<List<ChatItem>>, isWorking: Boolean, activeTurnId: String?,
        end: (ChatItem?, List<ChatItem>) -> TurnEnd = ::endOf,
    ): Map<Int, TurnEnd> {
        val turns = ArrayList<Turn>()
        // What the reader has sent since the last row of a reply.
        var sent: ChatItem? = null
        rows.forEachIndexed { index, row ->
            val first = row.firstOrNull() ?: return@forEachIndexed
            if (first.isCliSwitch || first.isLocal) return@forEachIndexed
            if (first.isFromUser) {
                // A second message sent into a turn does not start it again, also when it came before the first step.
                if (first.turnId == null || sent?.turnId != first.turnId) sent = first
                return@forEachIndexed
            }
            val id = row.firstNotNullOfOrNull { it.turnId }
            val above = turns.lastOrNull()?.takeIf { if (id != null && it.id != null) id == it.id else sent == null }
            val turn = above ?: Turn(id, sent).also(turns::add)
            if (turn.id == null) turn.id = id
            turn.items += row
            turn.end = index
            sent = null
        }
        val unanswered = sent
        fun isRunning(turn: Turn): Boolean = isWorking && when {
            activeTurnId != null && turns.any { it.id == activeTurnId } -> turn.id == activeTurnId
            turn !== turns.last() || (activeTurnId != null && turn.id != null) -> false
            // A message without a reply has already opened the next turn, unless it was sent into this one.
            else -> unanswered == null || (unanswered.turnId != null && unanswered.turnId == turn.id)
        }
        return turns.filterNot(::isRunning).associate { it.end to end(it.prompt, it.items) }
            .filterValues { it.seconds != null || it.files.isNotEmpty() }
    }

    /** The inline patch and drawer use the same marked file bodies as the closing card. */
    fun displayPatch(metadata: JsonElement?, patch: String?): String? {
        val edits = listedEdits(metadata, patch).filter { it.diff.isNotBlank() }
        if (edits.isEmpty()) return patch
        return buildString {
            for ((index, edit) in edits.withIndex()) {
                if (index > 0 && last() != '\n') append('\n')
                if (!edit.diff.startsWith("--- ") && !edit.diff.startsWith("diff --git ")) {
                    if (edit.path.startsWith('/')) append("--- ${edit.path}\n+++ ${edit.path}\n")
                    else append("--- a/${edit.path}\n+++ b/${edit.path}\n")
                }
                append(edit.diff)
            }
        }
    }

    private fun edits(item: ChatItem): List<Edit> {
        val patch = if (item.kind == "tool_call") ChangeRules.diff(item).takeIf(String::isNotBlank) else ToolCallRules.fileDiff(item)
        val listed = listedEdits(item.metadata, patch)
        if (listed.isNotEmpty()) return listed
        val fallback = if (patch != null && DiffRules.summarize(patch).files.isNotEmpty()) null else pathOf(item)
        if (patch == null) return listOfNotNull(fallback?.let { Edit(it, "") })
        return DiffRules.files(patch, fallback).mapNotNull { (path, part) ->
            (normalize(path) ?: normalize(DiffRules.summarize(part).files.firstOrNull()) ?: fallback)?.let { Edit(it, part) }
        }
    }

    /** Match each Codex body to its joined patch once. Either side may be missing a path or a body. */
    private fun listedEdits(metadata: JsonElement?, patch: String?): List<Edit> {
        val changes = (metadata as? JsonObject)?.get("changes") as? JsonArray ?: return emptyList()
        if (changes.isEmpty()) return emptyList()
        val joined = patch?.let { DiffRules.files(it) }.orEmpty().mapNotNullTo(ArrayList<Edit>()) { (path, part) ->
            normalize(path)?.let { Edit(it, part) }
        }
        val unnamed = patch?.takeIf { changes.size == 1 && joined.isEmpty() }
        val listed = changes.mapNotNull { entry ->
            val change = entry as? JsonObject ?: return@mapNotNull null
            val body = markedDiff(change)
            val path = normalize(change.stringAt("path")) ?: normalize(DiffRules.summarize(body).files.singleOrNull())
                ?: return@mapNotNull null
            val match = joined.firstOrNull { it.path == path } ?: joined.singleOrNull {
                (path.startsWith('/') != it.path.startsWith('/') && sameFile(it.path, path)) ||
                    it.diff.startsWith("--- $path\n+++ $path\n")
            }
            if (match != null) joined.remove(match)
            Edit(path, body.ifBlank { match?.diff ?: unnamed.orEmpty() })
        }
        return listed + joined
    }

    /** Codex sends a file it added or deleted as bare text. With a mark on every line it counts and reads like any other diff. */
    private fun markedDiff(change: JsonObject): String {
        val diff = change.stringAt("diff").orEmpty()
        val kind = (change["kind"] as? JsonObject)?.stringAt("type") ?: change.stringAt("kind") ?: change.stringAt("type")
        val mark = when (kind?.lowercase()) {
            "add", "create" -> '+'
            "delete", "remove" -> '-'
            else -> return diff
        }
        val lines = diff.removeSuffix("\n").split('\n')
        val opening = lines.firstOrNull { it.isNotBlank() } ?: return diff
        if (diffOpenings.any(opening::startsWith) || lines.all { it.startsWith(mark) }) return diff
        return lines.joinToString("\n") { "$mark$it" }
    }

    private fun pathOf(item: ChatItem): String? = normalize((item.metadata as? JsonObject)?.stringAt("path"))
        ?: normalize(ToolCallRules.details(item).path)
        ?: normalize(item.title?.takeIf { item.kind == "file_change" }?.let(::titlePath))

    private fun titlePath(title: String): String? = title.trim().replace(leadingVerb, "").takeIf { name ->
        name.lowercase() !in genericTitles &&
            ('/' in name || extension.containsMatchIn(name) || name.none(Char::isWhitespace))
    }

    private fun JsonObject.stringAt(key: String): String? = (this[key] as? JsonPrimitive)?.contentOrNull

    /** One spelling for each file, so edits that write its path differently still add up. */
    private fun normalize(path: String?): String? {
        val plain = path?.substringBefore('\t')?.trim()?.trim('"', '`') ?: return null
        val parts = ArrayList<String>()
        for (part in plain.split('/')) when {
            part.isEmpty() || part == "." -> Unit
            part == ".." && parts.isNotEmpty() && parts.last() != ".." -> parts.removeAt(parts.lastIndex)
            else -> parts += part
        }
        val joined = parts.joinToString("/")
        return (if (plain.startsWith('/')) "/$joined" else joined).takeIf { joined.isNotEmpty() && it != "/dev/null" }
    }

    /** A whole-turn diff names files from the repository root, a single edit often by their full path. */
    private fun sameFile(one: String, other: String) = one == other || one.endsWith("/$other") || other.endsWith("/$one")
}

/** The turn whose reply is still being written, if [active]. */
private data class StreamingReply(val active: Boolean, val turnId: String?) {
    fun covers(item: ChatItem) = active && item.status.isNullOrBlank() && item.turnId == turnId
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
    isWorking: Boolean, turnOpen: Boolean, newest: Boolean, streamingReply: StreamingReply,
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
        if (!MobileTranscript.isGroup(steps)) ChatItemBody(item, skin, isWorking, streamingReply, loadAttachment)
        else StepGroup(steps, skin, expanded, isWorking, turnOpen, newest, onToggle)
    }
}

/** [turnOpen]: the turn of these steps is not over. [newest]: nothing has come after them yet. */
@Composable
private fun StepGroup(
    steps: List<ChatItem>, skin: ProviderChatSkin, expanded: Boolean, isWorking: Boolean, turnOpen: Boolean, newest: Boolean,
    onToggle: () -> Unit,
) {
    val failed = remember(steps) { steps.count { StepRules.phaseOf(it.status) == ItemPhase.Failed } }
    val running = turnOpen && newest
    val title = stringResource(if (running) MobileTranscript.activity(steps) else R.string.mobile_work_details)
    val tone = if (failed > 0) MaterialTheme.colorScheme.error else skin.inkMuted
    Row(Modifier.fillMaxWidth().openable(expanded, speaksKorean(), onToggle).heightIn(min = 44.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        if (running) PulseDot(skin.pulse, active = isWorking)
        Text(title, Modifier.weight(1f, fill = false), color = skin.inkMuted, style = MaterialTheme.typography.labelLarge,
            maxLines = 1, overflow = TextOverflow.Ellipsis)
        if (failed > 0) Text(stringResource(R.string.mobile_steps_failed, failed), color = tone, style = MaterialTheme.typography.labelMedium)
        Chevron(expanded, skin.inkMuted)
    }
}

@Composable
private fun ChatItemBody(
    item: ChatItem, skin: ProviderChatSkin, isWorking: Boolean,
    streamingReply: StreamingReply,
    loadAttachment: AttachmentLoader,
) {
    if (ViewedImageRules.matches(item)) {
        val scope = LocalPreviewScope.current
        val preview = remember(item, scope) { ViewedImageRules.resolve(item, scope) }
        when {
            preview != null -> key(preview.attachmentId) {
                InlineImage(MarkdownImageRef(preview.name, "attachment:" + preview.attachmentId), preview.name, true, skin, loadAttachment)
            }
            StepRules.phaseOf(item.status) in setOf(ItemPhase.Active, ItemPhase.Pending) ->
                Text(tr("이미지 확인 중", "Viewing image"), color = skin.inkMuted, style = MaterialTheme.typography.labelMedium)
            else -> Text(tr("이미지를 확인할 수 없습니다.", "Image unavailable."), color = skin.inkMuted,
                style = MaterialTheme.typography.labelMedium)
        }
        return
    }
    if (item.isCliSwitch) {
        Text(item.text, color = skin.inkMuted, style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold)
        return
    }
    when (item.kind) {
        "message" -> {
            if (item.role != "assistant") Text(SettingsRules.prettify(item.role), color = skin.inkMuted,
                style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold)
            val attachments = remember(item.metadata) { AttachmentRules.parseAttachments(item.metadata) }
            if (attachments.isNotEmpty()) {
                AttachmentGallery(attachments, skin, loadAttachment)
            }
            if (item.text.isNotBlank() || attachments.isEmpty()) {
                ChatMarkdown(item.text, skin.prose, loadAttachment, skin = skin)
            }
            if (!streamingReply.covers(item) && VoiceText.isCompletedReply(item)) ReplyActions(item, skin)
        }
        "reasoning" -> ReasoningStep(item, skin, isWorking, loadAttachment)
        "tool_call", "subagent" -> ToolStep(item, skin, isWorking, loadAttachment)
        "command" -> CommandStep(item, skin, isWorking)
        "diff", "file_change" -> ChangeStep(item, skin, isWorking)
        "plan" -> ChatCard(skin) {
            PlanContent(item.title ?: stringResource(R.string.plan), item.planSteps, skin, isWorking)
            if (item.text.isNotEmpty()) ChatMarkdown(item.text, MaterialTheme.typography.bodyMedium, loadAttachment)
        }
        else -> ChatCard(skin) {
            val error = item.kind == "error"
            if (error && RateLimitRules.isSubscriptionLimit(item.text)) {
                Text(errorText(item.text), color = MaterialTheme.colorScheme.error)
                return@ChatCard
            }
            Text(item.title ?: when (item.kind) {
                "error" -> stringResource(R.string.error)
                "artifact" -> stringResource(R.string.artifact)
                else -> SettingsRules.prettify(item.kind)
            }, color = if (error) MaterialTheme.colorScheme.error else skin.accentInk, style = MaterialTheme.typography.titleSmall)
            if (item.text.isNotEmpty()) ChatMarkdown(item.text, MaterialTheme.typography.bodyMedium, loadAttachment)
            item.metadata?.let { RawDetails(it) }
        }
    }
}

/** Marks where another CLI took the chat over. It belongs to no turn. */
internal val ChatItem.isCliSwitch: Boolean get() = kind == "artifact" && title == "cli_switch"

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
internal class AttachmentLoader(
    val cached: suspend (String) -> File?, private val download: suspend (String) -> File?,
    val preview: suspend (String, Int) -> Bitmap? = { _, _ -> null },
) {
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
internal fun decodeSampledBitmap(path: String, maxDimPx: Int): Bitmap? =
    decodeSampled(maxDimPx, { BitmapFactory.decodeFile(path, it) }, { ExifInterface(path) })

private fun decodeSampledBitmap(bytes: ByteArray, maxDimPx: Int): Bitmap? =
    decodeSampled(maxDimPx, { BitmapFactory.decodeByteArray(bytes, 0, bytes.size, it) }, { ExifInterface(ByteArrayInputStream(bytes)) })

private fun decodeSampled(
    maxDimPx: Int, decode: (BitmapFactory.Options) -> Bitmap?, exif: () -> ExifInterface,
): Bitmap? = runCatching {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    decode(bounds)
    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
    var sample = 1
    val largest = maxOf(bounds.outWidth, bounds.outHeight)
    while (largest / sample > maxDimPx) {
        sample *= 2
    }
    val decoded = decode(BitmapFactory.Options().apply { inSampleSize = sample }) ?: return null
    // Not every format has EXIF data to read.
    val orientation = runCatching {
        exif().getAttributeInt(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL)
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
    // A late download must not move the reply below this message or shift a reader's scroll position.
    Box(Modifier.size(width = 260.dp, height = 220.dp), contentAlignment = Alignment.Center) {
        when {
            thumb != null -> Image(
                bitmap = thumb.asImageBitmap(),
                contentDescription = att.name,
                contentScale = ContentScale.Fit,
                modifier = Modifier.fillMaxSize().clip(shape).background(skin.chip)
                    .border(1.dp, skin.cardBorder, shape).clickable { showLightbox = true },
            )
            state == null -> Box(Modifier.fillMaxSize().clip(shape).background(skin.chip)
                .border(1.dp, skin.chipBorder, shape), contentAlignment = Alignment.Center) {
                CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp, color = skin.accentInk)
            }
            else -> FileAttachmentCard(att, skin, loadAttachment)
        }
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
                    if (att.kind == "pdf") Icons.Default.PictureAsPdf else Icons.AutoMirrored.Filled.InsertDriveFile,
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

/** An image written into Markdown as `![alt](src "title")`. */
internal data class MarkdownImageRef(val alt: String, val src: String, val title: String? = null)

/** A stretch of Markdown, and the images to show right below it. */
internal data class MarkdownImagePart(val text: String, val images: List<MarkdownImageRef>)

/** Finds the images in Markdown. One in a code block or between backticks is an example, not an image to show. */
private val LocalPreviewScope = staticCompositionLocalOf<String?> { null }

internal object MarkdownImageRules {
    private val attachmentPrefixes = listOf("attachment:", "/api/remote/chat/attachments/", "/api/chat/attachments/", "/api/harness/attachments/", "/api/remote/attachments/")
    private val dataImage = Regex("""data:image/[a-z0-9.+-]+(?:;[a-z0-9._=-]+)*;base64""", RegexOption.IGNORE_CASE)
    private val heading = Regex("""#{1,6}(?:\s|$)""")
    private val escaped = Regex("""\\([!-/:-@\[-`{-~])""")
    private val lineBreak = Regex("""\s*\n[ \t>]*""")
    // Bounds on what is read as one image, so that text full of unfinished ones stays cheap to scan.
    private const val MAX_LABEL = 2_000
    private const val MAX_ADDRESS = 8_000

    /** An image, where its markup starts and ends, and where the alt text inside that ends. */
    private class Found(val ref: MarkdownImageRef, val start: Int, val end: Int, val altEnd: Int)

    private enum class LineKind { Blank, Text, Heading, Row, Fence, Code }

    /** [text] is where the line's own words start, past any quote and list marks. */
    private class Line(
        val start: Int, val end: Int, val text: Int, val kind: LineKind,
        val quotes: Int, val listed: Boolean, val indented: Boolean,
    )

    private class Fence(val mark: Char, val length: Int, val quotes: Int)

    /** Every image in [markdown], in order. Check a source with [isSafeImageSource] before loading it. */
    fun extractImages(markdown: String): List<MarkdownImageRef> = images(markdown, lines(markdown)).map { it.ref }

    /** Web addresses, images written out in full, and the paired Mac's attachments. Nothing that reaches into this phone. */
    fun isSafeImageSource(src: String): Boolean {
        val value = src.trim()
        return when {
            value.startsWith("https://", ignoreCase = true) || value.startsWith("http://", ignoreCase = true) -> {
                val address = value.substringAfter("://")
                val path = address.takeWhile { it != '?' && it != '#' }
                path.substringBefore('/').isNotBlank() && value.none(Char::isISOControl) &&
                    path.split('/', '\\').none { it.replace("%2e", ".", ignoreCase = true) == ".." }
            }
            value.startsWith("data:", ignoreCase = true) ->
                dataImage.matches(value.substringBefore(',', "")) && value.length > value.indexOf(',') + 1
            else -> attachmentIdOrNull(value) != null
        }
    }

    fun attachmentIdOrNull(src: String): String? {
        val value = src.trim()
        val prefix = attachmentPrefixes.firstOrNull(value::startsWith) ?: return null
        return value.removePrefix(prefix).takeIf { id -> id.none { it in "/\\%" } && ".." !in id && AttachmentRules.validId(id) }
    }

    // Never open an absolute path on the phone. The Mac resolves the digest against
    // the current shared conversation before returning any image bytes.
    fun previewId(src: String, scope: String?): String? {
        if (scope == null || src.length > 4096) return null
        val path = src.removePrefix("file://")
        if (!path.startsWith('/') || path.startsWith("//") || path.startsWith("/api/") ||
            path.any(Char::isISOControl) || '\\' in path || path.split('/').any { it == "." || it == ".." } ||
            path.substringAfterLast('.').lowercase() !in setOf("png", "jpg", "jpeg", "gif", "webp")) return null
        return digestId(src, scope)
    }

    /** Hash the exact wire string, including the file URL prefix and any percent escapes. */
    fun digestId(src: String, scope: String): String? {
        val bytes = java.security.MessageDigest.getInstance("SHA-256").digest(src.toByteArray(Charsets.UTF_8))
        val hex = "0123456789abcdef"
        val digest = buildString { for (byte in bytes) {
            val v = byte.toInt() and 255
            append(hex[v shr 4]); append(hex[v and 15])
        } }
        return "preview1.$digest.$scope".takeIf(AttachmentRules::validId)
    }

    /**
     * Cuts [markdown] below each block that has images, so they show where they were written. Each image leaves its alt text,
     * or [unnamed], in the words around it. One that is not safe to load is left as it was written.
     */
    fun parts(markdown: String, unnamed: String, scope: String? = null): List<MarkdownImagePart> {
        val lines = lines(markdown)
        val images = images(markdown, lines).mapNotNull { image ->
            if (isSafeImageSource(image.ref.src)) image
            else previewId(image.ref.src, scope)?.let { id ->
                Found(image.ref.copy(src = "attachment:$id"), image.start, image.end, image.altEnd)
            }
        }
        val parts = ArrayList<MarkdownImagePart>()
        val text = StringBuilder()
        val shown = ArrayList<MarkdownImageRef>()
        var copied = 0
        fun close(end: Int) {
            text.append(markdown, copied, end)
            copied = end
            parts += MarkdownImagePart(text.toString().trim('\n', '\r'), shown.toList())
            text.clear()
            shown.clear()
        }
        var next = 0
        var inList = false
        var afterBlank = true
        var afterImage = false
        for (line in lines) {
            if (line.kind == LineKind.Blank || line.kind == LineKind.Code) {
                afterBlank = line.kind == LineKind.Blank && line.quotes == 0
                afterImage = false
                continue
            }
            val opensBlock = afterBlank || line.kind == LineKind.Heading || line.kind == LineKind.Fence
            // A list is never cut in two: its numbers would start over.
            val continuesList = inList && (line.listed || line.indented)
            if (line.listed) inList = true else if (opensBlock && !line.indented) inList = false

            val first = next
            while (next < images.size && images[next].start < line.end) next++
            val own = images.subList(first, next)
            // Alone on its line, an image needs no words to stand in for it. It joins the images above it, side by side.
            val alone = own.isNotEmpty() && line.kind == LineKind.Text && line.quotes == 0 && !line.indented && !inList &&
                standAlone(markdown, line, own)
            if (shown.isNotEmpty() && (opensBlock || afterImage) && !continuesList && !alone) close(line.start)
            for (image in own) {
                text.append(markdown, copied, image.start)
                if (!alone) text.append("▣ ").append(markdown.substring(image.start + 2, image.altEnd).ifBlank { unnamed })
                copied = image.end
                shown += image.ref
            }
            afterBlank = false
            afterImage = alone
        }
        close(markdown.length)
        return parts
    }

    private fun standAlone(markdown: String, line: Line, own: List<Found>): Boolean {
        var at = line.start
        for (image in own) {
            if (!markdown.isBlankIn(at, image.start)) return false
            at = image.end
        }
        return at <= line.end && markdown.isBlankIn(at, line.end)
    }

    private fun lines(markdown: String): List<Line> {
        val lines = ArrayList<Line>()
        var fence: Fence? = null
        var start = 0
        while (start <= markdown.length) {
            val stop = markdown.indexOf('\n', start).let { if (it < 0) markdown.length else it }
            val end = if (stop > start && markdown[stop - 1] == '\r') stop - 1 else stop
            var quotes = 0
            var text = start
            while (text < end && markdown[text] in "> \t") {
                if (markdown[text] == '>') quotes++
                text++
            }
            val indented = quotes == 0 && (text - start >= 2 || (text > start && markdown[start] == '\t'))
            val open = fence
            // A fence also ends with the quote it is in.
            if (open != null && quotes >= open.quotes) {
                val closes = text < end && markdown[text] == open.mark && runAt(markdown, text, end).let { run ->
                    run >= open.length && markdown.isBlankIn(text + run, end)
                }
                if (closes) fence = null
                lines += Line(start, end, text, LineKind.Code, quotes, listed = false, indented)
            } else {
                var listed = false
                while (true) {
                    text = afterListMark(markdown, text, end) ?: break
                    listed = true
                }
                fence = fenceAt(markdown, text, end, quotes, listed)
                val kind = when {
                    fence != null -> LineKind.Fence
                    text >= end -> if (listed) LineKind.Text else LineKind.Blank
                    markdown[text] == '|' -> LineKind.Row
                    heading.matchesAt(markdown, text) -> LineKind.Heading
                    else -> LineKind.Text
                }
                lines += Line(start, end, text, kind, quotes, listed, indented)
            }
            start = stop + 1
        }
        return lines
    }

    private fun afterListMark(markdown: String, at: Int, end: Int): Int? {
        var i = at
        if (i < end && markdown[i] in "-*+") i++ else {
            while (i < end && markdown[i] in '0'..'9' && i - at < 9) i++
            if (i == at || i >= end || markdown[i] !in ".)") return null
            i++
        }
        if (i < end && markdown[i] != ' ' && markdown[i] != '\t') return null
        while (i < end && (markdown[i] == ' ' || markdown[i] == '\t')) i++
        return i
    }

    private fun fenceAt(markdown: String, at: Int, end: Int, quotes: Int, listed: Boolean): Fence? {
        val checkbox = if (listed) Markdown.taskAt(markdown, at) else null
        val start = at + (checkbox?.value?.length ?: 0)
        if (start >= end || (checkbox == null && markdown[start] !in "`~")) return null
        val mark = Markdown.openingFence(markdown.substring(start, end))?.groupValues?.get(2) ?: return null
        return Fence(mark[0], mark.length, quotes)
    }

    private fun images(markdown: String, lines: List<Line>): List<Found> {
        val found = ArrayList<Found>()
        if ("![" !in markdown) return found
        // Backticks and brackets pair up within a paragraph, so its lines are read as one.
        var from = -1
        var to = 0
        var quotes = 0
        fun flush() {
            if (from >= 0) scan(markdown, from, to, found)
            from = -1
        }
        for (line in lines) {
            if (line.kind != LineKind.Text || line.listed || line.quotes != quotes) flush()
            quotes = line.quotes
            when (line.kind) {
                LineKind.Text -> {
                    if (from < 0) from = line.text
                    to = line.end
                }
                LineKind.Heading -> scan(markdown, line.text, line.end, found)
                LineKind.Row -> {
                    var cell = line.text
                    var i = line.text
                    while (i < line.end) {
                        if (markdown[i] == '|') {
                            scan(markdown, cell, i, found)
                            cell = i + 1
                        }
                        i += if (markdown[i] == '\\') 2 else 1
                    }
                    scan(markdown, cell, line.end, found)
                }
                LineKind.Blank, LineKind.Fence, LineKind.Code -> Unit
            }
        }
        flush()
        return found
    }

    private fun scan(markdown: String, from: Int, to: Int, found: MutableList<Found>) {
        var i = from
        while (i < to) when {
            markdown[i] == '\\' -> i += 2
            markdown[i] == '`' -> i = afterCode(markdown, i, to)
            markdown[i] == '!' && i + 1 < to && markdown[i + 1] == '[' -> {
                val image = imageAt(markdown, i, to)
                if (image != null) found += image
                i = image?.end ?: (i + 2)
            }
            else -> i++
        }
    }

    /** The image that opens at [at], or null if what follows does not make one. */
    private fun imageAt(markdown: String, at: Int, to: Int): Found? {
        var i = at + 2
        val altLimit = minOf(to, i + MAX_LABEL)
        var depth = 1
        while (i < altLimit) {
            when (markdown[i]) {
                '\\' -> i++
                '`' -> {
                    i = afterCode(markdown, i, to)
                    continue
                }
                '[' -> depth++
                ']' -> depth--
            }
            if (depth == 0) break
            i++
        }
        val altEnd = i
        if (depth != 0 || altEnd + 1 >= to || markdown[altEnd + 1] != '(') return null

        i = afterSpace(markdown, altEnd + 2, to)
        val bracketed = i < to && markdown[i] == '<'
        if (bracketed) i++
        val srcStart = i
        // Only an image written out in full may be longer than any address.
        val srcLimit = if (markdown.startsWith("data:", i, ignoreCase = true)) to else minOf(to, i + MAX_ADDRESS)
        var parens = 0
        while (i < srcLimit) {
            val c = markdown[i]
            if (bracketed) {
                if (c == '>' || c == '<' || c == '\n') break
            } else {
                if (c <= ' ' || (c == ')' && parens == 0)) break
                if (c == '(') parens++ else if (c == ')') parens--
            }
            i += if (c == '\\') 2 else 1
        }
        val srcEnd = i
        if (srcEnd == srcStart || srcEnd >= srcLimit) return null
        if (bracketed && markdown[i++] != '>') return null

        var title: String? = null
        val gap = afterSpace(markdown, i, to)
        if (gap in i + 1 until to && markdown[gap] in "\"'(") {
            val quote = if (markdown[gap] == '(') ')' else markdown[gap]
            val titleLimit = minOf(to, gap + MAX_LABEL)
            var close = gap + 1
            while (close < titleLimit && markdown[close] != quote) close += if (markdown[close] == '\\') 2 else 1
            if (close >= titleLimit) return null
            title = unescape(markdown.substring(gap + 1, close))
            i = afterSpace(markdown, close + 1, to)
        } else i = gap
        if (i >= to || markdown[i] != ')') return null

        val alt = unescape(markdown.substring(at + 2, altEnd).replace(lineBreak, " ")).trim()
        return Found(MarkdownImageRef(alt, unescape(markdown.substring(srcStart, srcEnd)).trim(), title), at, i + 1, altEnd)
    }

    /** Past the code that opens at [at], or just past its backticks if nothing closes them. */
    private fun afterCode(markdown: String, at: Int, to: Int): Int {
        val open = runAt(markdown, at, to)
        var i = at + open
        while (i < to) {
            if (markdown[i] != '`') {
                i++
                continue
            }
            val run = runAt(markdown, i, to)
            i += run
            if (run == open) return i
        }
        return at + open
    }

    /** How many times in a row the character at [at] stands there. */
    private fun runAt(markdown: String, at: Int, end: Int): Int {
        var i = at
        while (i < end && markdown[i] == markdown[at]) i++
        return i - at
    }

    private fun afterSpace(markdown: String, at: Int, to: Int): Int {
        var i = at
        while (i < to && markdown[i].isWhitespace()) i++
        return i
    }

    private fun String.isBlankIn(from: Int, to: Int): Boolean = (from until to).all { this[it].isWhitespace() }

    private fun unescape(text: String): String = if ('\\' in text) text.replace(escaped, "$1") else text
}

/** [MarkdownText], with the images it names below their block as thumbnails that open to a view that zooms. */
@Composable
private fun ChatMarkdown(
    text: String, style: TextStyle, loadAttachment: AttachmentLoader, modifier: Modifier = Modifier, skin: ProviderChatSkin? = null,
) {
    if ("![" !in text) return PlainMarkdown(text, style, modifier, skin)
    val unnamed = if (speaksKorean()) "이미지" else "Image"
    val scope = LocalPreviewScope.current
    val parts = remember(text, unnamed, scope) { MarkdownImageRules.parts(text, unnamed, scope) }
    if (parts.all { it.images.isEmpty() }) return PlainMarkdown(text, style, modifier, skin)
    Column(modifier, verticalArrangement = Arrangement.spacedBy(8.dp)) {
        for (part in parts) {
            if (part.text.isNotBlank()) PlainMarkdown(part.text, style, Modifier, skin)
            if (part.images.isNotEmpty()) InlineImages(part.images, unnamed, skin, loadAttachment)
        }
    }
}

/** Without a [skin] of its own to pass on, it leaves [MarkdownText] to its default. */
@Composable
private fun PlainMarkdown(text: String, style: TextStyle, modifier: Modifier, skin: ProviderChatSkin?) {
    if (skin == null) MarkdownText(text, modifier, style = style) else MarkdownText(text, modifier, style = style, skin = skin)
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun InlineImages(images: List<MarkdownImageRef>, unnamed: String, skin: ProviderChatSkin?, loadAttachment: AttachmentLoader) {
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        images.forEachIndexed { index, image ->
            key(index, image.src) { InlineImage(image, image.alt.ifBlank { unnamed }, large = images.size == 1, skin, loadAttachment) }
        }
    }
}

/** The outcome of reading an image. It has no [bitmap] if the image could not be read. */
private class ReadImage(val bitmap: Bitmap?)

/** Single screenshots use the available width. Keep galleries on a regular grid. */
@Composable
private fun InlineImage(image: MarkdownImageRef, name: String, large: Boolean, skin: ProviderChatSkin?, loadAttachment: AttachmentLoader) {
    val korean = speaksKorean()
    val look: ProviderChatSkin? = skin ?: LocalChatSkin.current
    val colors = MaterialTheme.colorScheme
    val muted = look?.inkMuted ?: colors.onSurfaceVariant
    val shape = RoundedCornerShape(10.dp)
    var zoomed by rememberSaveable { mutableStateOf(false) }
    var attempt by remember { mutableIntStateOf(0) }
    val read by produceState(InlineImageStore.cached(image.src)?.let(::ReadImage), attempt) {
        if (value?.bitmap == null) {
            value = null
            value = ReadImage(InlineImageStore.thumbnail(image.src, loadAttachment))
        }
    }
    val thumbnail = read?.bitmap
    val previewFailed = image.src.startsWith("attachment:preview1.") && read != null && thumbnail == null
    if (previewFailed) {
        Surface(onClick = { attempt++ }, shape = shape, color = look?.chip ?: colors.surfaceContainerHigh) {
            Row(Modifier.fillMaxWidth().heightIn(min = 56.dp).padding(horizontal = 12.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Icon(Icons.Outlined.BrokenImage, null, tint = muted, modifier = Modifier.size(20.dp))
                Text(tr("이미지가 만료되었거나 열 수 없습니다.", "Image expired or unavailable."), Modifier.weight(1f),
                    style = MaterialTheme.typography.bodySmall, color = muted)
                Text(tr("다시 시도", "Retry"), style = MaterialTheme.typography.labelLarge, color = look?.accentInk ?: colors.primary)
            }
        }
        return
    }
    val tile = if (large) Modifier.widthIn(max = 420.dp).fillMaxWidth() else Modifier.width(132.dp)
    val frame = if (large && thumbnail != null) {
        Modifier.heightIn(min = 56.dp, max = 220.dp).aspectRatio(thumbnail.width.toFloat() / thumbnail.height)
    } else Modifier.height(if (large) 132.dp else 96.dp)
    Column(tile.clip(shape)
        .clickable(onClickLabel = if (korean) "크게 보기" else "Zoom in", role = Role.Button) { zoomed = true },
        verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Box(Modifier.fillMaxWidth().then(frame).clip(shape).background(look?.chip ?: colors.surfaceContainerHigh)
            .border(1.dp, look?.chipBorder ?: colors.outlineVariant, shape), contentAlignment = Alignment.Center) {
            when {
                thumbnail != null -> Image(thumbnail.asImageBitmap(), name, Modifier.fillMaxSize(), contentScale = ContentScale.Fit)
                read == null -> CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp, color = muted)
                else -> Icon(Icons.Outlined.BrokenImage, if (korean) "이미지를 불러오지 못함" else "Image not loaded",
                    Modifier.size(24.dp), tint = muted)
            }
        }
        Text(name, Modifier.padding(horizontal = 4.dp, vertical = 2.dp), color = muted, style = MaterialTheme.typography.labelSmall,
            maxLines = 2, overflow = TextOverflow.Ellipsis)
    }
    if (zoomed) InlineImageZoom(image, name, thumbnail, loadAttachment) {
        zoomed = false
        // Opening it tried again, and may have got through where the thumbnail had not.
        if (thumbnail == null) attempt++
    }
}

/** How far an opened image is zoomed in, and how far it was dragged from the middle of the screen. */
internal data class ImageZoom(val scale: Float = 1f, val offset: Offset = Offset.Zero) {
    /** Zooms by [change] around [point], then drags by [pan], and never past the edge of what filled the [screen]. */
    fun moved(change: Float, pan: Offset, point: Offset, screen: IntSize): ImageZoom {
        val next = (scale * change).coerceIn(1f, MAX)
        if (next == 1f) return ImageZoom()
        val focus = point - Offset(screen.width / 2f, screen.height / 2f)
        val moved = focus - (focus - offset) * (next / scale) + pan
        val reachX = screen.width * (next - 1f) / 2f
        val reachY = screen.height * (next - 1f) / 2f
        return ImageZoom(next, Offset(moved.x.coerceIn(-reachX, reachX), moved.y.coerceIn(-reachY, reachY)))
    }

    /** What a double tap does: in around [point], or all the way back out. */
    fun toggled(point: Offset, screen: IntSize): ImageZoom =
        if (scale > 1f) ImageZoom() else moved(DOUBLE_TAP, Offset.Zero, point, screen)

    private companion object {
        const val MAX = 5f
        const val DOUBLE_TAP = 2.5f
    }
}

@Composable
private fun InlineImageZoom(
    image: MarkdownImageRef, name: String, thumbnail: Bitmap?, loadAttachment: AttachmentLoader, onDismiss: () -> Unit,
) {
    val korean = speaksKorean()
    val uriHandler = LocalUriHandler.current
    val read by produceState<ReadImage?>(null, image.src) { value = ReadImage(InlineImageStore.full(image.src, loadAttachment)) }
    var zoom by remember { mutableStateOf(ImageZoom()) }
    Dialog(onDismissRequest = onDismiss, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Box(Modifier.fillMaxSize().background(Color.Black.copy(alpha = 0.96f))) {
            Box(Modifier.fillMaxSize()
                .pointerInput(Unit) { detectTapGestures(onDoubleTap = { zoom = zoom.toggled(it, size) }) }
                .pointerInput(Unit) { detectTransformGestures { centroid, pan, change, _ -> zoom = zoom.moved(change, pan, centroid, size) } },
                contentAlignment = Alignment.Center) {
                val bitmap = read?.bitmap ?: thumbnail
                when {
                    bitmap != null -> Image(bitmap.asImageBitmap(), name, Modifier.fillMaxSize().graphicsLayer {
                        scaleX = zoom.scale
                        scaleY = zoom.scale
                        translationX = zoom.offset.x
                        translationY = zoom.offset.y
                    }, contentScale = ContentScale.Fit)
                    read == null -> CircularProgressIndicator(color = Color.White)
                    else -> Column(Modifier.padding(32.dp), horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(10.dp)) {
                        Icon(Icons.Outlined.BrokenImage, null, Modifier.size(40.dp), tint = Color.White.copy(alpha = 0.7f))
                        Text(name, color = Color.White, style = MaterialTheme.typography.titleMedium, textAlign = TextAlign.Center)
                        Text(if (korean) "이미지를 불러올 수 없습니다. 연결을 확인한 뒤 다시 열어 보세요."
                            else "This image couldn't be loaded. Check your connection, then open it again.",
                            color = Color.White.copy(alpha = 0.7f), style = MaterialTheme.typography.bodyMedium, textAlign = TextAlign.Center)
                    }
                }
            }
            Row(Modifier.fillMaxWidth().align(Alignment.TopCenter).background(Color.Black.copy(alpha = 0.55f))
                .padding(horizontal = 8.dp, vertical = 10.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = onDismiss) { Icon(Icons.Default.Close, stringResource(R.string.close), tint = Color.White) }
                Text(name, Modifier.weight(1f), color = Color.White, style = MaterialTheme.typography.titleSmall, maxLines = 2,
                    overflow = TextOverflow.Ellipsis)
                // Its link is no longer in the text, and a browser opens formats this view cannot, such as SVG.
                if (image.src.startsWith("http", ignoreCase = true)) IconButton(onClick = { runCatching { uriHandler.openUri(image.src) } }) {
                    Icon(Icons.AutoMirrored.Filled.OpenInNew, stringResource(R.string.attachment_open_external), tint = Color.White)
                }
            }
        }
    }
}

/** Reads the images that Markdown names. Thumbnails stay in memory, so scrolling back to one neither fetches nor decodes it again. */
private object InlineImageStore {
    private const val THUMBNAIL_PX = 720
    private const val FULL_PX = 2048
    private const val MAX_BYTES = 8 * 1024 * 1024
    private const val TIMEOUT_MS = 6_000
    // A timeout only covers each step, and a server that sends a byte at a time would pass every one.
    private const val DEADLINE_MS = 30_000L

    // A reply can name dozens of images. Reading a few at a time bounds the memory they take.
    private val slots = Semaphore(3)
    private val thumbnails = object : LruCache<String, Bitmap>(24 * 1024 * 1024) {
        override fun sizeOf(key: String, value: Bitmap): Int = value.allocationByteCount
    }
    private val downloads = object : LruCache<String, ByteArray>(2 * MAX_BYTES) {
        override fun sizeOf(key: String, value: ByteArray): Int = value.size
    }

    fun cached(src: String): Bitmap? = thumbnails.get(keyOf(src))

    suspend fun thumbnail(src: String, loadAttachment: AttachmentLoader): Bitmap? =
        cached(src) ?: read(src, THUMBNAIL_PX, loadAttachment)?.also {
            if (!src.startsWith("attachment:preview1.")) thumbnails.put(keyOf(src), it)
        }

    suspend fun full(src: String, loadAttachment: AttachmentLoader): Bitmap? = read(src, FULL_PX, loadAttachment)

    /** An image written out in full can be megabytes long, too much to keep as a key. */
    private fun keyOf(src: String) = if (src.length <= 2_048) src else "${src.length}:${src.hashCode()}:${src.takeLast(64)}"

    private suspend fun read(src: String, maxDimPx: Int, loadAttachment: AttachmentLoader): Bitmap? {
        val id = MarkdownImageRules.attachmentIdOrNull(src)
        if (id != null) {
            if (id.startsWith("preview1.")) return slots.withPermit { loadAttachment.preview(id, maxDimPx) }
            val file = loadAttachment(id) ?: return null
            return withContext(Dispatchers.IO) { decodeSampledBitmap(file.absolutePath, maxDimPx) }
        }
        if (!MarkdownImageRules.isSafeImageSource(src)) return null
        return slots.withPermit {
            withContext(Dispatchers.IO) {
                val bytes = if (src.startsWith("data:", ignoreCase = true)) written(src) else download(src)
                bytes?.let { decodeSampledBitmap(it, maxDimPx) }
            }
        }
    }

    private fun written(src: String): ByteArray? {
        val base64 = src.substringAfter(',')
        if (base64.length / 4L * 3 > MAX_BYTES) return null
        return runCatching { Base64.decode(base64, Base64.DEFAULT) }.getOrNull()
    }

    private suspend fun download(src: String): ByteArray? =
        downloads.get(src) ?: withTimeoutOrNull(DEADLINE_MS) { fetch(src) }?.also { downloads.put(src, it) }

    private suspend fun fetch(src: String): ByteArray? = withContext(Dispatchers.IO) {
        var connection: HttpURLConnection? = null
        try {
            connection = URL(src.replace(" ", "%20")).openConnection() as HttpURLConnection
            connection.connectTimeout = TIMEOUT_MS
            connection.readTimeout = TIMEOUT_MS
            connection.setRequestProperty("Accept", "image/*")
            // The default names this phone's model and Android version.
            connection.setRequestProperty("User-Agent", "nocap")
            if (connection.responseCode !in 200..299 || connection.contentLength > MAX_BYTES) return@withContext null
            connection.inputStream.use { input ->
                val bytes = ByteArrayOutputStream()
                val buffer = ByteArray(16 * 1024)
                while (true) {
                    ensureActive()
                    val count = input.read(buffer)
                    if (count < 0) break
                    if (bytes.size() + count > MAX_BYTES) return@withContext null
                    bytes.write(buffer, 0, count)
                }
                bytes.toByteArray()
            }
        } catch (error: CancellationException) {
            throw error
        } catch (_: Exception) {
            null
        } finally {
            connection?.disconnect()
        }
    }
}

// ChatGPT and Antigravity both call a reasoning step a "Thought"; Claude calls it "Thinking".
@Composable
private fun thoughtLabel(provider: Provider) =
    if (provider == Provider.Codex) stringResource(R.string.reasoning_antigravity) else reasoningLabel(provider)

/** What a step shows once opened. Empty steps cannot be opened. */
@Composable
private fun StepBody(
    item: ChatItem, heading: String?, loadAttachment: AttachmentLoader,
    detail: ToolDetails = remember(item) { ToolCallRules.details(item) },
) {
    item.toolName?.takeIf { it != heading }?.let { Text(it, fontWeight = FontWeight.SemiBold) }
    detail.summary?.takeIf { it != heading }?.let { Text(it, style = MaterialTheme.typography.bodyMedium) }
    detail.command?.let { CodeBlock(it) }
    ToolOperands(detail)
    item.cwd?.let { Text(it, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant) }
    if (item.text.isNotBlank() && item.text != detail.output && item.text != detail.summary)
        ChatMarkdown(item.text, MaterialTheme.typography.bodyMedium, loadAttachment)
    if (detail.output.isNotBlank()) {
        if (item.kind == "reasoning") ChatMarkdown(detail.output, MaterialTheme.typography.bodyMedium, loadAttachment)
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

/** What a step is and, in a quieter tone, what it is about: one text, so that neither part keeps room the other needs. */
@Composable
private fun RowScope.StepLine(title: String, detail: String?, style: TextStyle, detailStyle: TextStyle, skin: ProviderChatSkin) {
    val line = buildAnnotatedString {
        append(title)
        if (!detail.isNullOrEmpty()) withStyle(detailStyle.toSpanStyle().copy(color = skin.inkMuted)) { append("  $detail") }
    }
    Text(line, Modifier.weight(1f), style = style, maxLines = 1, overflow = TextOverflow.Ellipsis)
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
                val about = MaterialTheme.typography.labelMedium
                StepLine(title, detail, MaterialTheme.typography.labelLarge.copy(fontWeight = FontWeight.SemiBold),
                    if (monoDetail) about.copy(fontFamily = FontFamily.Monospace) else about, skin)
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
private fun ReasoningStep(item: ChatItem, skin: ProviderChatSkin, isWorking: Boolean, loadAttachment: AttachmentLoader) {
    var open by rememberSaveable(item.id) { mutableStateOf(false) }
    val label = thoughtLabel(skin.provider)
    // While it is being written, its last sentence is not a whole one.
    val writing = isWorking && StepRules.isOpen(item, unmarked = true)
    val detail = remember(item.text, writing) { StepRules.closingSentence(item.text, writing) }
        ?: item.title?.takeIf { it !in genericReasoningTitles }
    val expanded = open.takeIf { item.text.isNotEmpty() || item.metadata != null }
    val body: @Composable ColumnScope.() -> Unit = { StepBody(item, label, loadAttachment) }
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
private fun ToolStep(item: ChatItem, skin: ProviderChatSkin, isWorking: Boolean, loadAttachment: AttachmentLoader) {
    val summary = remember(item) { StepRules.summary(item) }
    // Antigravity calls a step by the whole path it is about. What it does there, and the end of the path, say more.
    val pathOnly = item.title?.startsWith('/') == true
    val name = when {
        pathOnly -> summary.tool ?: stringResource(if (isRunningStatus(item.status)) summary.work.doing else summary.work.did)
        else -> item.title?.takeIf(String::isNotBlank) ?: ToolCallRules.toolName(item)
            ?: stringResource(if (item.kind == "subagent") R.string.subagent else R.string.tool_call)
    }
    // Claude reports an edit as a tool call. It reads as the change it made, like any other provider's diff.
    val patch = remember(item) { ToolCallRules.itemDiff(item) }
    val details = remember(item) { ToolCallRules.details(item) }
    if (patch != null && details.output.isBlank() && details.durationSeconds == null) {
        ChangeBlock(patch, name, item.status, skin, isWorking, treeVerb = if (item.toolName == "Write") "Write" else "Update")
        return
    }
    var open by rememberSaveable(item.id) { mutableStateOf(false) }
    val argument = remember(item, name) {
        summary.detail.takeIf { pathOnly } ?: summary.say?.takeIf { it != name } ?: ToolCallRules.argument(details.command, item.metadata)
    }
    val expanded = open.takeIf { item.hasStepBody }
    val body: @Composable ColumnScope.() -> Unit = {
        patch?.let { ChangeBlock(it, name, item.status, skin, isWorking) }
        StepBody(item, name, loadAttachment, details)
    }
    when (skin.stepStyle) {
        StepStyle.Inline -> Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(Modifier.fillMaxWidth().clip(RoundedCornerShape(8.dp)).clickable(enabled = expanded != null) { open = !open }
                .padding(vertical = 7.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(7.dp)) {
                Text(stringResource(R.string.history_called), color = skin.inkMuted, style = MaterialTheme.typography.bodyMedium)
                StepLine(name, argument, MaterialTheme.typography.bodyMedium.copy(fontFamily = FontFamily.Monospace),
                    MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace), skin)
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
    val say = remember(item) { StepRules.summary(item).say }
    val line = say ?: remember(command) { command.lineSequence().firstOrNull { it.isNotBlank() }?.trim() ?: command }
    if (skin.stepStyle == StepStyle.Tree) {
        TreeStep(skin, "Bash", line, item.status, treeResult(item.status, details.output, isWorking), open, { open = !open }, isWorking, body)
    } else StepCard(skin, stringResource(R.string.command), line, item.status, open, { open = !open }, isWorking, monoDetail = say == null, body = body)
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

@StringRes
internal fun changeLabelRes(style: StepStyle, status: String?): Int? =
    unsuccessfulStatusRes(status) ?: R.string.status_pending.takeIf { status?.lowercase() == "pending" }
        ?: R.string.history_edited.takeIf { style == StepStyle.Inline }

/** A change in the active skin's form. [treeVerb] is Claude Code's word for it: "Update" for an edit, "Write" for a new file. */
@Composable
private fun ChangeBlock(diff: String, title: String, status: String?, skin: ProviderChatSkin, isWorking: Boolean, treeVerb: String = "Update") {
    val label = changeLabelRes(skin.stepStyle, status)?.let { stringResource(it) }
    when (skin.stepStyle) {
        StepStyle.Inline, StepStyle.Card -> ChatCard(skin) { DiffView(diff, title, verb = label, inChat = true) }
        StepStyle.Tree -> {
            val summary = remember(diff) { DiffRules.summarize(diff) }
            val file = when (summary.files.size) {
                0 -> title
                1 -> ToolCallRules.shortPath(summary.files[0])
                else -> pluralStringResource(R.plurals.diff_files, summary.files.size, summary.files.size)
            }
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                TreeStep(skin, treeVerb, file, status ?: "completed", label ?: "+${summary.added} −${summary.removed}", null, {}, isWorking) {}
                Box(Modifier.padding(start = 25.dp)) { ChatCard(skin) { DiffView(diff, title, inChat = true) } }
            }
        }
    }
}

/** Closes a finished turn with the files it changed: a line of names until it is opened, and then each file opens to its diff. */
@Composable
private fun TurnChangedFilesCard(files: List<TurnChangedFile>, skin: ProviderChatSkin, onOpen: () -> Unit) {
    val korean = speaksKorean()
    var open by rememberSaveable { mutableStateOf(false) }
    var openPaths by rememberSaveable { mutableStateOf(arrayListOf<String>()) }
    val count = if (korean) "파일 ${files.size}개" else if (files.size == 1) "1 file" else "${files.size} files"
    Surface(Modifier.fillMaxWidth(), shape = skin.cardShape, color = skin.card, contentColor = skin.ink,
        border = BorderStroke(1.dp, skin.cardBorder)) {
        Column {
            Column(Modifier.fillMaxWidth().openable(open, korean) {
                if (!open) onOpen()
                open = !open
            }.padding(horizontal = 12.dp, vertical = 10.dp), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Row(Modifier.weight(1f), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(if (korean) "변경된 파일" else "Changed Files", Modifier.weight(1f, fill = false), maxLines = 1,
                            overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold)
                        Surface(shape = CircleShape, color = skin.chip, contentColor = skin.inkMuted, border = BorderStroke(1.dp, skin.chipBorder)) {
                            Text("${files.size}", Modifier.padding(horizontal = 8.dp, vertical = 2.dp).semantics { contentDescription = count },
                                style = MaterialTheme.typography.labelSmall)
                        }
                    }
                    if (open) LineCounts(files.sumOf { it.additions }, files.sumOf { it.deletions })
                    Chevron(open, skin.inkMuted)
                }
            }
            if (open) for (file in files) key(file.path) {
                HorizontalDivider(color = skin.cardBorder)
                val shown = file.path in openPaths
                ChangedFileRow(file, skin, shown, korean) {
                    if (!shown) onOpen()
                    openPaths = ArrayList(openPaths).apply { if (shown) remove(file.path) else add(file.path) }
                }
            }
        }
    }
}

@Composable
private fun ChangedFileRow(file: TurnChangedFile, skin: ProviderChatSkin, open: Boolean, korean: Boolean, onToggle: () -> Unit) {
    Column {
        Row(Modifier.fillMaxWidth().openable(open, korean, onToggle).padding(horizontal = 12.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            // The short name is what fits. Opening the row is also how to tell two files of one name apart.
            Text(if (open) file.path else file.shortPath, Modifier.weight(1f), fontFamily = FontFamily.Monospace,
                style = MaterialTheme.typography.bodySmall, maxLines = if (open) Int.MAX_VALUE else 1, overflow = TextOverflow.Ellipsis)
            LineCounts(file.additions, file.deletions)
            Chevron(open, skin.inkMuted)
        }
        if (open) Box(Modifier.padding(start = 12.dp, end = 12.dp, bottom = 10.dp)) {
            if (file.diff.isNotBlank()) DiffText(file.diff, remember(file.diff) { DiffRules.summarize(file.diff) }, wrap = true)
            else Text(if (korean) "표시할 인라인 변경 내역 없음" else "No inline diff available", color = skin.inkMuted,
                style = MaterialTheme.typography.bodySmall)
        }
    }
}

/** A tap opens or closes this, and a screen reader says which it is. */
private fun Modifier.openable(open: Boolean, korean: Boolean, onToggle: () -> Unit): Modifier =
    clickable(role = Role.Button, onClick = onToggle).semantics {
        stateDescription = if (korean) { if (open) "펼쳐짐" else "접힘" } else { if (open) "Expanded" else "Collapsed" }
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

/**
 * The changes of one file at a time. [inChat] it names the file from the chat's folder, with the folder on a line of its own
 * where both do not fit on one, and leaves out the lines that would repeat it. Elsewhere it has room for the whole path.
 */
@Composable
internal fun DiffView(diff: String, title: String? = null, verb: String? = null, wrapOverride: Boolean? = null, inChat: Boolean = false) {
    val files = remember(diff, title) { DiffRules.files(diff, title) }
    var selected by remember(files) { mutableIntStateOf(0) }
    var wrap by rememberSaveable { mutableStateOf(true) }
    val (path, patch) = files[selected]
    val body = remember(patch, inChat) { if (inChat && path != null) DiffRules.withoutFileNames(patch) else patch }
    val summary = remember(body) { DiffRules.summarize(body) }
    val folder = LocalChatFolder.current
    val name = path?.let { if (inChat) ToolCallRules.within(folder, it) else it } ?: stringResource(R.string.diff)
    // Cut off, it would not say which file this is.
    var split by remember(name, LocalConfiguration.current) { mutableStateOf(false) }
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            verb?.let { Text(it, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.labelLarge) }
            Text(if (split) name.substringAfterLast('/') else name, Modifier.weight(1f),
                style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold,
                maxLines = if (inChat && !split) 1 else Int.MAX_VALUE, overflow = TextOverflow.StartEllipsis,
                onTextLayout = { if (inChat && it.isLineEllipsized(0)) split = true })
            DiffCount(summary)
            CopyButton(patch, compact = true)
        }
        if (split && '/' in name) Text(name.substringBeforeLast('/'), color = MaterialTheme.colorScheme.onSurfaceVariant,
            style = MaterialTheme.typography.labelMedium)
        if (wrapOverride == null) Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            WrapToggle(wrap) { wrap = !wrap }
            DiffFileChips(files, selected) { selected = it }
        }
        key(selected) { DiffText(body, summary, wrapOverride ?: wrap) }
    }
}

@Composable
private fun additionInk() = if (isSystemInDarkTheme()) Color(0xFF4ADE80) else Color(0xFF16A34A)

@Composable
internal fun DiffCount(summary: DiffSummary) = LineCounts(summary.added, summary.removed)

@Composable
private fun LineCounts(added: Int, removed: Int) {
    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        Text("+$added", color = additionInk(), fontFamily = FontFamily.Monospace,
            style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold)
        Text("−$removed", color = MaterialTheme.colorScheme.error, fontFamily = FontFamily.Monospace,
            style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold)
    }
}

/** [DiffLine], plus the note a diff leaves where a file's last line has no line break. */
internal enum class ExtendedDiffLineKind { Header, Hunk, Added, Removed, Context, NoNewlineAtEof }

/** True for the diff's own `\ No newline at end of file`. In a changed or context line the backslash is never the first character. */
internal fun isNoNewlineAtEofDiffLine(line: String): Boolean {
    if (!line.startsWith("\\ ")) return false
    val note = line.substring(2).trim()
    return note.equals("No newline at end of file", ignoreCase = true) || note.startsWith("파일 끝에 개행")
}

internal fun classifyExtendedDiffLines(diff: String): List<ExtendedDiffLineKind> =
    extendDiffKinds(diff.split('\n'), DiffRules.summarize(diff).kinds)

private fun extendDiffKinds(lines: List<String>, kinds: List<DiffLine>): List<ExtendedDiffLineKind> = lines.mapIndexed { index, line ->
    if (isNoNewlineAtEofDiffLine(line)) ExtendedDiffLineKind.NoNewlineAtEof else when (kinds.getOrNull(index)) {
        DiffLine.Header -> ExtendedDiffLineKind.Header
        DiffLine.Hunk -> ExtendedDiffLineKind.Hunk
        DiffLine.Added -> ExtendedDiffLineKind.Added
        DiffLine.Removed -> ExtendedDiffLineKind.Removed
        DiffLine.Context, null -> ExtendedDiffLineKind.Context
    }
}

@Composable
private fun DiffText(diff: String, summary: DiffSummary, wrap: Boolean) {
    val plus = additionInk()
    val minus = MaterialTheme.colorScheme.error
    val meta = MaterialTheme.colorScheme.secondary
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val plusWash = plus.copy(alpha = .12f)
    val minusWash = minus.copy(alpha = .12f)
    val noNewline = if (speaksKorean()) " ⊘ 파일 끝에 개행 없음 " else " ⊘ No newline at end of file "
    val lines = remember(diff) { diff.split('\n') }
    val kinds = remember(diff, summary) { extendDiffKinds(lines, summary.kinds) }
    // A trailing newline is not a line to fold away.
    val hidden = remember(diff) { DiffRules.hidden(diff.trimEnd('\n').count { it == '\n' } + 1) }
    var all by rememberSaveable { mutableStateOf(false) }
    val shown = if (all || hidden == 0) lines.size else DiffRules.FOLD_LINES
    val rendered = remember(diff, kinds, shown, plus, minus, meta, muted, noNewline) {
        buildAnnotatedString {
            for (index in 0 until shown) {
                val line = lines[index]
                if (index > 0) append('\n')
                when (kinds[index]) {
                    // File headers and hunk markers are structure, not changes.
                    ExtendedDiffLineKind.Header, ExtendedDiffLineKind.Hunk ->
                        withStyle(SpanStyle(color = meta, fontWeight = FontWeight.SemiBold)) { append(line) }
                    ExtendedDiffLineKind.Added -> withStyle(SpanStyle(color = plus, background = plusWash)) { append(line) }
                    ExtendedDiffLineKind.Removed -> withStyle(SpanStyle(color = minus, background = minusWash)) { append(line) }
                    // A note about the file, so it must not read as a line of its code.
                    ExtendedDiffLineKind.NoNewlineAtEof -> withStyle(SpanStyle(color = muted, background = muted.copy(alpha = 0.14f),
                        fontStyle = FontStyle.Italic)) { append(noNewline) }
                    ExtendedDiffLineKind.Context -> append(line)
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
