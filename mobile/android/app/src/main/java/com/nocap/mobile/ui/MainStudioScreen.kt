package com.nocap.mobile.ui

import android.text.format.DateUtils
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.annotation.StringRes
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.ArrowForward
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.ExpandLess
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.outlined.Folder
import androidx.compose.material.icons.outlined.Inbox
import androidx.compose.material.icons.outlined.Forum
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import java.text.Normalizer
import java.time.OffsetDateTime
import kotlin.math.roundToInt
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.intOrNull


// Titles a harness gives a thread before it has a real one. They only repeat the provider name.
private val placeholderTitles = setOf("", "openai codex", "codex", "claude code", "claude", "antigravity", "agy", "new chat", "untitled")

@Composable
private fun displayTitle(title: String) =
    if (title.trim().lowercase() in placeholderTitles) stringResource(R.string.new_chat) else title

/** The file changes of a thread's latest turn, read from whichever shape the provider reports them in. */
internal object ChangeRules {
    private val editTools = setOf("Edit", "Write", "MultiEdit", "NotebookEdit")
    private val failed = setOf("failed", "error", "declined", "denied", "rejected")

    /** Codex and Antigravity report a change as its own item; Claude as an Edit or Write tool call. */
    fun isChange(item: ChatItem): Boolean = item.kind == "diff" || item.kind == "file_change" ||
        (item.kind == "tool_call" && (item.toolName in editTools || !item.diff.isNullOrBlank()) && item.status !in failed)

    /** The unified diff [item] contributes, or "" when it carries none. */
    fun diff(item: ChatItem): String = when (item.kind) {
        "diff", "file_change" -> ToolCallRules.itemDiff(item).orEmpty()
        "tool_call" -> if (isChange(item)) item.diff?.takeIf(String::isNotBlank) ?: claudePatch(item) else ""
        else -> ""
    }

    /** Title and diff of every change in the last turn that changed anything. */
    fun latestTurn(items: List<ChatItem>): List<Pair<String?, String>> {
        val last = items.lastOrNull { isChange(it) && diff(it).isNotBlank() } ?: return emptyList()
        return items.filter { it.turnId == last.turnId && isChange(it) }
            .mapNotNull { item -> diff(item).takeIf { it.isNotBlank() }?.let { item.title to it } }
    }

    private fun JsonObject?.string(key: String) = (this?.get(key) as? JsonPrimitive)?.takeIf { it.isString }?.content
    private fun JsonObject.int(key: String) = (get(key) as? JsonPrimitive)?.intOrNull ?: 0

    // Claude attaches structured hunks to the tool result. Until the result arrives (or for a
    // new file, which has no hunks) the call's own input says what is being written.
    private fun claudePatch(item: ChatItem): String {
        val root = item.metadata as? JsonObject ?: return ""
        val result = root["tool_use_result"] as? JsonObject
        val input = root["input"] as? JsonObject ?: (root["block"] as? JsonObject)?.get("input") as? JsonObject
        val path = result.string("filePath") ?: input.string("file_path") ?: input.string("notebook_path") ?: return ""
        val body = ArrayList<String>()
        for (hunk in (result?.get("structuredPatch") as? JsonArray).orEmpty()) {
            val lines = ((hunk as? JsonObject)?.get("lines") as? JsonArray ?: continue)
                .mapNotNull { (it as? JsonPrimitive)?.takeIf { line -> line.isString }?.content }
            body += "@@ -${hunk.int("oldStart")},${hunk.int("oldLines")} +${hunk.int("newStart")},${hunk.int("newLines")} @@"
            body += lines
        }
        if (body.isEmpty() && input != null) {
            val edits = (input["edits"] as? JsonArray)?.mapNotNull { it as? JsonObject } ?: listOf(input)
            for (edit in edits) {
                val old = edit.string("old_string")?.takeIf { it.isNotEmpty() }?.lines().orEmpty()
                val new = (edit.string("new_string") ?: edit.string("content") ?: edit.string("new_source"))
                    ?.takeIf { it.isNotEmpty() }?.lines().orEmpty()
                if (old.isEmpty() && new.isEmpty()) continue
                body += "@@ -${if (old.isEmpty()) 0 else 1},${old.size} +${if (new.isEmpty()) 0 else 1},${new.size} @@"
                old.mapTo(body) { "-$it" }
                new.mapTo(body) { "+$it" }
            }
        }
        return if (body.isEmpty()) "" else (listOf("--- $path", "+++ $path") + body).joinToString("\n")
    }
}

/** Naming and matching shared by the inbox and the project list. */
internal object DrawerRules {
    fun folderName(cwd: String?): String? = cwd?.trim()?.trimEnd('/')?.substringAfterLast('/')?.takeIf { it.isNotEmpty() }

    /** The Mac's project name, else the folder the chat ran in. */
    fun projectLabel(row: RemoteRecentSession): String? = row.project?.trim()?.takeIf { it.isNotEmpty() } ?: folderName(row.cwd)

    fun terms(query: String): List<String> = query.lowercase().split(' ', '\t', '\n').filter { it.isNotEmpty() }

    /** Every term must appear in at least one of [fields]. */
    fun matches(terms: List<String>, vararg fields: String?): Boolean =
        terms.all { term -> fields.any { it != null && it.lowercase().contains(term) } }

    fun needsRepair(connection: ConnectionStatus): Boolean =
        connection.status == "repair_required" || (connection.status == "error" && connection.message == "endpoint_gone")
}

private fun fold(text: String) = Normalizer.normalize(text, Normalizer.Form.NFC).trim().lowercase()

/** The project a live thread belongs to: its folder, or the repository its worktree was cut from. */
private fun projectName(cwd: String?): String? =
    cwd?.takeIf { it.isNotBlank() }?.let { InboxRules.folderName(InboxRules.projectRoot(it)) }?.takeIf { it.isNotEmpty() }

/** What the home screen remembers while a chat is open over it. */
@Stable
private class HomeState(tab: Int = 0, query: String = "", filter: String? = null, expanded: List<String> = emptyList()) {
    /** 0 is the inbox, 1 the projects. */
    var tab by mutableIntStateOf(tab)
    var query by mutableStateOf(query)
    /** A [Provider] name, or null for every provider. */
    var filter by mutableStateOf(filter)
    /** Keys of the projects whose chats are listed. */
    var expanded by mutableStateOf(expanded)
    var quota by mutableStateOf(false)
    val provider get() = Provider.entries.find { it.name == filter }

    companion object {
        val Saver = listSaver<HomeState, Any?>(
            save = { listOf(it.tab, it.query, it.filter, ArrayList(it.expanded)) },
            restore = { HomeState(it[0] as Int, it[1] as String, it[2] as String?, (it[3] as List<*>).filterIsInstance<String>()) },
        )
    }
}

internal fun ChatCommand.Plan.submitPlan(
    current: ProviderSettings, editSettings: (ProviderSettings) -> Boolean, sendTurn: (String, ProviderSettings) -> Boolean,
): Boolean {
    val planned = when (current) {
        is ProviderSettings.Claude -> current.copy(permissionMode = "plan")
        is ProviderSettings.Antigravity -> current.copy(mode = "plan")
        is ProviderSettings.Codex -> return false
    }
    return if (prompt.isBlank()) editSettings(planned) else sendTurn(prompt, planned)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun MainStudioScreen(state: MobileUiState, session: SessionUi, studio: NocapViewModel) {
    val drafts = rememberSaveableStateHolder()
    val status = state.connection.status
    val online = status == "connected"
    val effectiveAllowWrite = session.effectiveAllowWrite(state)
    val effectiveAllowApprovals = session.effectiveAllowApprovals(state)
    val canWrite = online && effectiveAllowWrite && !studio.commandPending
    val canApprove = online && effectiveAllowApprovals && !studio.commandPending
    // The inbox is home. A chat, or a read-only transcript of a Mac session, opens over it and Back returns to it.
    val preview = session.previewSource?.takeUnless { session.homeVisible }
    val previewProvider = preview?.providerKind
    val side = studio.sideChat
    val mainId = side?.parent?.threadId ?: state.selectedThreadId
    val snapshot = if (session.homeVisible || preview != null) null else
        state.activeSnapshot?.takeIf { it.thread.threadId == mainId } ?: side?.parentSnapshot
    val thread = if (session.homeVisible || preview != null) null
    else state.threads.find { it.threadId == mainId } ?: side?.parent ?: snapshot?.thread
    // Until the Mac confirms a selection, and once an open chat is closed, the inbox stays on screen.
    val detail = previewProvider != null || thread != null
    val capability = state.capabilities.find { it.provider == thread?.provider }
    val dark = isSystemInDarkTheme()
    val skin = (previewProvider ?: thread?.provider)?.let { remember(it, dark) { providerChatSkin(it, dark) } }
    val neutral = MaterialTheme.colorScheme
    val chatColors = remember(skin, neutral) { skin?.colorScheme(neutral) ?: neutral }
    var newChat by rememberSaveable(studio.linkVersion) { mutableStateOf(false) }
    // The project folder the new chat was asked for, or null to let the dialog pick the newest one.
    var newChatCwd by rememberSaveable { mutableStateOf<String?>(null) }
    var newChatProvider by rememberSaveable { mutableStateOf<Provider?>(null) }
    var preferences by rememberSaveable(studio.linkVersion) { mutableStateOf(false) }
    var confirmUnpair by rememberSaveable(studio.linkVersion) { mutableStateOf(false) }
    var showDiff by rememberSaveable(thread?.threadId, studio.linkVersion) { mutableStateOf(false) }
    val review = studio.review
    // Held here, above the screen switch, so the inbox is as it was left on the way back.
    val home = rememberSaveable(saver = HomeState.Saver) { HomeState() }
    val inboxList = rememberLazyListState()
    val projectList = rememberLazyListState()
    val approvals = snapshot?.pendingApprovals.orEmpty()
    val goHome: () -> Unit = {
        studio.showHome()
    }
    BackHandler(enabled = detail, onBack = goHome)

    val opening = studio.opening
    // Codex reports one diff per turn. Claude and Antigravity report edits as items (Claude as
    // Edit/Write tool calls), so the latest turn's items stand in when there is no turn diff.
    val items = snapshot?.items.orEmpty()
    val changes = remember(items) { items.filter(ChangeRules::isChange) }
    val diffs = remember(snapshot?.latestDiff, changes) {
        val turnDiff = snapshot?.latestDiff?.takeIf { it.isNotBlank() }
        if (turnDiff != null) listOf<Pair<String?, String>>(null to turnDiff) else ChangeRules.latestTurn(changes)
    }
    val changedLines = remember(diffs) { diffs.sumOf { DiffRules.summarize(it.second).changed } }
    val workspaces = remember(state.recentCwds, state.threads, state.recentSessions) {
        WorkspaceRules.merge(state.recentCwds, state.threads, state.recentSessions)
    }
    val rejected = state.lastCommandAck?.takeUnless { it.ok }
    val problem = (session.error ?: state.lastError ?: rejected?.let { it.error ?: stringResource(R.string.command_declined) }
        ?: thread?.lastError)?.takeUnless { it == studio.dismissedProblem }
    val needsRepair = DrawerRules.needsRepair(state.connection)

    AnimatedContent(detail, transitionSpec = { fadeIn(tween(180)) togetherWith fadeOut(tween(120)) }, label = "screen") { open ->
        if (!open) {
            HomeScreen(state, session, studio, home, inboxList, projectList, allowWrite = effectiveAllowWrite, canWrite = canWrite,
                problem = problem, onConnection = { preferences = true },
                onNewChat = { cwd ->
                    newChatProvider = null
                    newChatCwd = cwd
                    newChat = true
                },
                onApprove = studio::reviewThread)
        } else if (skin == null) {
            // The chat has just closed and this side of the transition is fading out.
            Box(Modifier.fillMaxSize())
        } else MaterialTheme(colorScheme = chatColors) {
            CompositionLocalProvider(LocalChatSkin provides skin) {
                // The activity pads this screen inside the system bars. Painting past the bounds
                // carries the workspace canvas under the status and navigation bars as well.
                Scaffold(Modifier.fillMaxSize().drawBehind {
                    drawRect(skin.canvas, Offset(-size.width, -size.height), Size(size.width * 3, size.height * 3))
                }, containerColor = skin.canvas, contentColor = skin.ink, contentWindowInsets = WindowInsets(0, 0, 0, 0),
                    topBar = {
                        Column {
                            TopAppBar(
                                title = {
                                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                                        ProviderEmblem(skin.provider, size = 26.dp, dark = dark)
                                        Column {
                                            Text(displayTitle(preview?.title ?: thread?.title.orEmpty()), maxLines = 1,
                                                overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleMedium,
                                                fontFamily = skin.titleFont, fontWeight = FontWeight.SemiBold)
                                            if (preview != null) PreviewStatusLine(preview, skin)
                                        }
                                    }
                                },
                                navigationIcon = {
                                    IconButton(onClick = goHome) {
                                        Icon(Icons.AutoMirrored.Filled.ArrowBack, stringResource(R.string.back_to_inbox))
                                    }
                                },
                                actions = {
                                    if (thread != null && effectiveAllowWrite) IconButton(
                                        onClick = { studio.openSideChat(thread) }, enabled = canWrite && capability?.available == true) {
                                        Icon(Icons.Outlined.Forum, sideChatTitle(thread.provider))
                                    }
                                    // Read-only pairings are explained where the composer would be; this one still needs saying.
                                    if (!effectiveAllowWrite && effectiveAllowApprovals) Pill(stringResource(R.string.approvals_only), amber())
                                    if (thread != null && approvals.isNotEmpty()) {
                                        val tone = amber()
                                        Surface(onClick = { studio.reviewThread(thread.threadId) }, shape = CircleShape,
                                            color = tone.copy(alpha = .14f), contentColor = tone) {
                                            Row(Modifier.heightIn(min = 30.dp).padding(horizontal = 11.dp), verticalAlignment = Alignment.CenterVertically,
                                                horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                                Surface(Modifier.size(6.dp), shape = CircleShape, color = tone) {}
                                                Text(stringResource(R.string.needs_approval) + " " + approvals.size,
                                                    style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold, maxLines = 1)
                                            }
                                        }
                                    }
                                    if (diffs.isNotEmpty()) TextButton(onClick = { showDiff = true },
                                        colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.onBackground)) {
                                        Text(stringResource(R.string.diff))
                                        Spacer(Modifier.width(6.dp))
                                        Badge(containerColor = MaterialTheme.colorScheme.secondaryContainer,
                                            contentColor = MaterialTheme.colorScheme.onSecondaryContainer) { Text(changedLines.toString()) }
                                    }
                                    Spacer(Modifier.width(8.dp))
                                },
                                expandedHeight = 56.dp, windowInsets = WindowInsets(0, 0, 0, 0),
                                colors = TopAppBarDefaults.topAppBarColors(containerColor = skin.topBar, scrolledContainerColor = skin.topBar,
                                    navigationIconContentColor = MaterialTheme.colorScheme.onBackground,
                                    titleContentColor = MaterialTheme.colorScheme.onBackground,
                                    actionIconContentColor = MaterialTheme.colorScheme.onBackground),
                            )
                            if (thread != null) ThreadStatusLine(thread, skin, snapshot?.tokenUsage)
                            HorizontalDivider()
                        }
                    }) { bars ->
                    Column(Modifier.fillMaxSize().padding(bars)) {
                        if (!online) Row(Modifier.fillMaxWidth().padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                            ConnectionPill(state.connection)
                            Spacer(Modifier.weight(1f))
                            // A button fill is not always readable as bare text, so these take the skin's text accent.
                            val action = ButtonDefaults.textButtonColors(contentColor = skin.accentInk)
                            when (status) {
                                "disconnected", "error", "repair_required" ->
                                    TextButton(enabled = !session.busy, onClick = studio::reconnect, colors = action) {
                                        Text(stringResource(R.string.reconnect))
                                    }
                                "auth_revoked" -> TextButton(onClick = { preferences = true }, colors = action) {
                                    Text(stringResource(R.string.connection))
                                }
                                else -> Spacer(Modifier.height(40.dp))
                            }
                        }
                        // The pairing stays in place: scanning a new QR replaces it, backing out keeps retrying.
                        if (needsRepair) RepairBanner(onScan = studio::openPairing)
                        if (status == "update_required") UpdateNotice(state.connection)
                        if (problem != null) ProblemBanner(problem) { studio.dismissError(problem) }
                        // A new, resumed or continued chat can take the Mac a while to start.
                        if (opening) OpeningBar()
                        val waiting = state.threads.firstOrNull { it.pendingApprovalCount > 0uL && it.threadId != thread?.threadId }
                        if (approvals.isEmpty() && waiting != null) {
                            Surface(onClick = {
                                studio.reviewThread(waiting.threadId)
                            }, modifier = Modifier.fillMaxWidth(), color = amber().copy(alpha = .16f), contentColor = amber()) {
                                Text(stringResource(R.string.approval_waiting_elsewhere, displayTitle(waiting.title)), Modifier.padding(12.dp),
                                    maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.labelLarge)
                            }
                        }
                        if (preview != null && previewProvider != null) {
                            key(preview.rowKey) {
                                SessionPreview(preview, previewProvider, session.previewTranscript, session.previewError, skin,
                                    effectiveAllowWrite, canWrite, onRetry = { studio.openSessionPreview(preview) },
                                    onContinue = { studio.continueInCli(it) })
                            }
                        } else if (thread != null) {
                            key(thread.threadId) { ChatCanvas(snapshot, skin, Modifier.weight(1f)) }
                            UnavailableBanner(capability)
                            val liveSettings = capability?.supportsLiveSettings == true
                            drafts.SaveableStateProvider(thread.threadId) {
                                val draft = rememberSaveable(stateSaver = TextFieldValue.Saver) { mutableStateOf(TextFieldValue()) }
                                var nextTurnSettings by rememberSaveable(thread.settings, stateSaver = providerSettingsSaver) { mutableStateOf(thread.settings) }
                                var settingsEdited by key(thread.settings) {
                                    rememberSaveable(thread.threadId) { mutableStateOf(false) }
                                }
                                val current = if (!liveSettings && settingsEdited) nextTurnSettings else thread.settings
                                val settings = SettingsRules.forApprovalScope(current, effectiveAllowApprovals)
                                fun editSettings(updated: ProviderSettings): Boolean {
                                    if (liveSettings) return studio.updateSettings(thread.threadId, updated)
                                    nextTurnSettings = updated
                                    settingsEdited = true
                                    return true
                                }
                                fun sendTurn(prompt: String, turnSettings: ProviderSettings?): Boolean {
                                    val queued = studio.sendTurn(thread.threadId, prompt, turnSettings)
                                    if (queued) settingsEdited = false
                                    return queued
                                }
                                Composer(thread, capability, effectiveAllowWrite, canWrite, allowApprovals = effectiveAllowApprovals,
                                    settings = settings, turnSettings = if (!liveSettings && settingsEdited) settings else null,
                                    rateLimit = snapshot?.rateLimit, onSendTurn = ::sendTurn, onSettings = { editSettings(it) },
                                    studio = studio, skin = skin, draftState = draft, onLocalCommand = { action ->
                                        when (action) {
                                            is ChatCommand.SideChat -> studio.openSideChat(thread, action.question)
                                            is ChatCommand.Plan -> action.submitPlan(settings, ::editSettings, ::sendTurn)
                                            ChatCommand.Fork -> studio.forkThread(thread)
                                            ChatCommand.Diff -> {
                                                showDiff = true
                                                true
                                            }
                                            ChatCommand.Clear -> {
                                                newChatProvider = thread.provider
                                                newChatCwd = thread.cwd
                                                newChat = true
                                                true
                                            }
                                            ChatCommand.Send, is ChatCommand.Hint -> false
                                        }
                                    })
                                if (side != null && !side.returning) {
                                    SideChatBottomSheet(side, state, studio, skin, canWrite) { reply ->
                                        val old = draft.value
                                        val start = old.selection.min
                                        val prefix = if (start == old.text.length && old.text.lastOrNull()?.isWhitespace() == false) "\n" else ""
                                        val inserted = prefix + reply
                                        draft.value = TextFieldValue(old.text.replaceRange(start, old.selection.max, inserted),
                                            TextRange(start + inserted.length))
                                        studio.dismissSideChat()
                                    }
                                }
                            }
                        }
                    }
                }

                // Sheets opened from a chat belong to it, so they wear its skin too.
                if (showDiff) DiffBottomSheet(diffs, skin) { showDiff = false }
                if (review != null && thread != null && review.threadId == thread.threadId && snapshot != null &&
                    (approvals.isNotEmpty() || thread.pendingApprovalCount == 0uL || studio.submittedApproval?.threadId == review.threadId)) {
                    key(review, studio.linkVersion) {
                        ApprovalBottomSheet(approvals, effectiveAllowApprovals, canApprove, onDismiss = studio::closeApproval,
                            submitted = studio.submittedApproval?.takeIf { it.threadId == review.threadId },
                            ack = studio.commandFor("approval")?.ack, skin = skin, initialApprovalId = review.approvalId,
                            onResolve = studio::resolveApproval)
                    }
                }
            }
        }
    }

    if (newChat) {
        NewThreadDialog(state.capabilities, state.cookOrder, workspaces, newChatProvider, canWrite, studio.createAck, { studio.leaveCreate(); newChat = false },
            studio::createThread, allowApprovals = effectiveAllowApprovals, opening = opening, initialCwd = newChatCwd, queueError = state.lastError)
    }
    if (preferences) ConnectionDialog(state, session, onClose = { preferences = false }, studio, onUnpair = { confirmUnpair = true })
    if (confirmUnpair) {
        AlertDialog(onDismissRequest = { confirmUnpair = false }, title = { Text(stringResource(R.string.unpair_title)) },
            text = { Text(stringResource(R.string.unpair_body)) },
            confirmButton = {
                TextButton(enabled = !session.busy, onClick = {
                    confirmUnpair = false
                    studio.logout()
                }, colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error)) {
                    Text(stringResource(R.string.unpair))
                }
            },
            dismissButton = { TextButton(onClick = { confirmUnpair = false }) { Text(stringResource(R.string.cancel)) } })
    }
}

/**
 * The first screen: what needs the user, what is running and what just finished
 * across every provider, then the Mac's recent chats; or the same chats grouped
 * by project. The search box and the provider chips narrow both tabs.
 */
@Composable
private fun HomeScreen(
    state: MobileUiState, session: SessionUi, studio: NocapViewModel, home: HomeState, inboxList: LazyListState,
    projectList: LazyListState, allowWrite: Boolean, canWrite: Boolean, problem: String?, onConnection: () -> Unit,
    onNewChat: (String?) -> Unit, onApprove: (String) -> Unit,
) {
    val context = LocalContext.current
    val dark = isSystemInDarkTheme()
    val colors = MaterialTheme.colorScheme
    val online = state.connection.status == "connected"
    val needsRepair = DrawerRules.needsRepair(state.connection)
    val unread = session.unreadDoneIds
    val filter = home.provider
    var confirmClose by rememberSaveable { mutableStateOf<String?>(null) }
    // Rows are keyed by id, and a repeated key crashes a lazy list.
    // The Mac should never repeat one, but the lists must not depend on that.
    val threads = remember(state.threads) { state.threads.distinctBy { it.threadId } }
    // A session that is already live is listed once, as the live chat.
    val archived = remember(state.recentSessions, threads) {
        state.recentSessions.distinctBy { it.provider to it.id }.filter { threads.liveThreadFor(it) == null }
    }
    val needle = remember(home.query) { fold(home.query) }
    val matchedLive = remember(threads, unread, home.query) { InboxRules.partition(threads, unread, home.query) }
    val matchedRecent = remember(archived, needle) {
        archived.filter { row ->
            needle.isEmpty() || listOf(row.title, DrawerRules.projectLabel(row), row.preview).any { it != null && needle in fold(it) }
        }
    }
    val sections = remember(matchedLive, threads, unread, home.query, filter) {
        if (filter == null) matchedLive else InboxRules.partition(threads, unread, home.query, filter)
    }
    val recents = remember(matchedRecent, filter) { matchedRecent.filter { filter == null || it.providerKind == filter } }
    // The tab's badge counts everything that wants a look, whatever is being searched for.
    val attention = remember(threads, unread) { InboxRules.partition(threads, unread) }
    val groups = remember(threads, archived, state.recentCwds, unread, home.query, filter) {
        ProjectGroupRules.build(threads, archived, state.recentCwds, unread, home.query, filter)
    }
    val refused = studio.createAck?.takeUnless { it.ok }
    val readOnly = { Toast.makeText(context, R.string.read_only_hint, Toast.LENGTH_SHORT).show() }
    val openRecent: (RemoteRecentSession) -> Unit = { row ->
        if (allowWrite) studio.resumeSession(row) else studio.openSessionPreview(row)
    }
    val closeLive: (HarnessThreadSummary) -> Unit = { row ->
        // A chat that is still working is not closed on a stray tap.
        if (InboxRules.statusOf(row, emptySet()) == AgentInboxStatus.Idle) studio.closeThread(row.threadId) else confirmClose = row.threadId
    }

    Column(Modifier.fillMaxSize()) {
        Row(Modifier.fillMaxWidth().padding(start = 20.dp, end = 14.dp, top = 10.dp, bottom = 8.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Text("nocap", style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.Black, letterSpacing = (-0.5).sp)
            Spacer(Modifier.weight(1f))
            state.cookOrder.minByOrNull { it.rank }?.let { first -> CookChip(first.provider, home.quota) { home.quota = !home.quota } }
            // Always open ConnectionDialog so Unpair/Reconnect stay reachable; RepairBanner below offers 1-tap QR rescan.
            ConnectionChip(state.connection, needsRepair, onConnection)
        }
        AnimatedVisibility(home.quota && state.cookOrder.isNotEmpty()) { QuotaStrip(state.cookOrder) }
        // The pairing stays in place: scanning a new QR replaces it, backing out keeps retrying.
        if (needsRepair) RepairBanner(onScan = studio::openPairing)
        if (state.connection.status == "update_required") UpdateNotice(state.connection)
        if (problem != null) ProblemBanner(problem) { studio.dismissError(problem) }
        if (studio.opening) OpeningBar()

        Column(Modifier.padding(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            SegmentedTabs(home.tab, attention.needsYou.size + attention.working.size + attention.doneUnread.size,
                urgent = attention.needsYou.isNotEmpty(), dark = dark, modifier = Modifier.padding(top = 4.dp)) { home.tab = it }
            SearchField(home.query) { home.query = it }
        }
        Row(Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 16.dp, vertical = 10.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            val live = matchedLive.needsYou + matchedLive.working + matchedLive.doneUnread + matchedLive.idleLive
            FilterPill(stringResource(R.string.filter_all), live.size + matchedRecent.size, filter == null, null) { home.filter = null }
            for (provider in Provider.entries) {
                val count = live.count { it.provider == provider } + matchedRecent.count { it.providerKind == provider }
                FilterPill(provider.shortLabel(), count, filter == provider, provider) {
                    home.filter = provider.name.takeUnless { filter == provider }
                }
            }
        }
        HorizontalDivider()
        if (!allowWrite) ReadOnlyHint()

        Box(Modifier.weight(1f).fillMaxWidth()) {
            // Room under the last row for the + button.
            val listPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 2.dp, bottom = 96.dp)
            if (home.tab == 0) LazyColumn(Modifier.fillMaxSize(), inboxList, listPadding) {
                if (sections.isEmpty && recents.isEmpty()) item(key = "empty") { EmptyHome(online) }
                val live = listOf(
                    Triple(AgentInboxStatus.NeedsYou, R.string.inbox_needs_you, sections.needsYou),
                    Triple(AgentInboxStatus.Working, R.string.inbox_working, sections.working),
                    Triple(AgentInboxStatus.DoneUnread, R.string.inbox_done, sections.doneUnread),
                )
                for ((status, title, rows) in live) {
                    if (rows.isEmpty()) continue
                    item(key = "header:$status") { SectionHeader(title, rows.size, status, dark) }
                    items(rows, key = { "live:" + it.threadId }) { row ->
                        AgentCard(row, status, dark, Modifier.padding(bottom = 8.dp).animateItem(),
                            onOpen = { studio.selectThread(row.threadId) }, onApprove = { onApprove(row.threadId) })
                    }
                }
                if (sections.idleLive.isNotEmpty() || recents.isNotEmpty()) {
                    item(key = "header:recent") { SectionHeader(R.string.inbox_recent, sections.idleLive.size + recents.size, null, dark) }
                }
                items(sections.idleLive, key = { "live:" + it.threadId }) { row ->
                    ChatRow(row.provider, row.title, projectName(row.cwd), row.updatedAt, Modifier.animateItem(),
                        worktree = InboxRules.worktreeBadge(row.cwd),
                        trailing = if (allowWrite) ({ CloseAction(studio.closingThread == row.threadId, canWrite) { closeLive(row) } }) else null,
                        onOpen = { studio.selectThread(row.threadId) })
                }
                items(recents, key = { "recent:" + it.rowKey }) { row ->
                    RecentChatRow(row, studio, refused, allowWrite, Modifier.animateItem()) { openRecent(row) }
                }
            } else LazyColumn(Modifier.fillMaxSize(), projectList, listPadding) {
                if (groups.isEmpty()) item(key = "empty") { EmptyHome(online) }
                for (group in groups) {
                    // A search lists its matches without a tap on every project.
                    val expanded = group.key in home.expanded || needle.isNotEmpty()
                    item(key = "project:" + group.key) {
                        ProjectCard(group, expanded, canWrite, Modifier.padding(top = 8.dp).animateItem(),
                            onToggle = { home.expanded = if (group.key in home.expanded) home.expanded - group.key else home.expanded + group.key },
                            onNew = { if (canWrite) onNewChat(group.cwd) else if (!allowWrite) readOnly() })
                    }
                    if (!expanded) continue
                    items(group.liveThreads, key = { "project:${group.key}:live:${it.threadId}" }) { row ->
                        ChatRow(row.provider, row.title, null, row.updatedAt, Modifier.padding(start = 12.dp).animateItem(),
                            worktree = InboxRules.worktreeBadge(row.cwd), status = InboxRules.statusOf(row, unread),
                            trailing = if (allowWrite) ({ CloseAction(studio.closingThread == row.threadId, canWrite) { closeLive(row) } }) else null,
                            onOpen = { studio.selectThread(row.threadId) })
                    }
                    items(group.recentSessions, key = { "project:${group.key}:recent:${it.rowKey}" }) { row ->
                        RecentChatRow(row, studio, refused, allowWrite, Modifier.padding(start = 12.dp).animateItem(), showProject = false) { openRecent(row) }
                    }
                }
            }
            FloatingActionButton(onClick = { if (canWrite) onNewChat(null) else if (!allowWrite) readOnly() },
                modifier = Modifier.align(Alignment.BottomEnd).navigationBarsPadding().padding(16.dp).alpha(if (canWrite) 1f else .45f),
                shape = RoundedCornerShape(16.dp), containerColor = colors.primary, contentColor = colors.onPrimary) {
                Icon(Icons.Default.Add, stringResource(R.string.new_chat))
            }
        }
    }

    confirmClose?.let { id ->
        val row = state.threads.find { it.threadId == id }
        if (row == null) confirmClose = null else AlertDialog(onDismissRequest = { confirmClose = null },
            title = { Text(stringResource(R.string.close_chat)) }, text = { Text(displayTitle(row.title)) },
            confirmButton = {
                TextButton(enabled = canWrite, onClick = {
                    confirmClose = null
                    studio.closeThread(id)
                }, colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error)) {
                    Text(stringResource(R.string.close_chat))
                }
            },
            dismissButton = { TextButton(onClick = { confirmClose = null }) { Text(stringResource(R.string.cancel)) } })
    }
}

/** The account to burn first. A tap unfolds every account's remaining quota. */
@Composable
private fun CookChip(provider: Provider, open: Boolean, onToggle: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    Surface(onClick = onToggle, shape = CircleShape, color = if (open) colors.surfaceVariant else Color.Transparent,
        border = BorderStroke(1.dp, colors.outlineVariant)) {
        Row(Modifier.heightIn(min = 30.dp).padding(horizontal = 10.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            Text("🔥 #1", style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold, maxLines = 1)
            BrandDot(provider)
            Text(provider.shortLabel(), style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold,
                color = provider.accent(), maxLines = 1)
        }
    }
}

@Composable
private fun ConnectionChip(connection: ConnectionStatus, needsRepair: Boolean, onClick: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val tone = when {
        connection.status == "connected" -> StatusColors.Done
        needsRepair || connection.status == "auth_revoked" -> colors.error
        else -> StatusColors.NeedsYou
    }
    Surface(onClick = onClick, shape = CircleShape, color = Color.Transparent, border = BorderStroke(1.dp, colors.outlineVariant)) {
        Row(Modifier.heightIn(min = 30.dp).padding(horizontal = 10.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            Surface(Modifier.size(6.dp), shape = CircleShape, color = tone) {}
            Text(connectionLabel(connection),
                style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold, maxLines = 1)
        }
    }
}

@Composable
private fun SegmentedTabs(selected: Int, attention: Int, urgent: Boolean, dark: Boolean, modifier: Modifier = Modifier, onSelect: (Int) -> Unit) {
    val colors = MaterialTheme.colorScheme
    Surface(modifier.fillMaxWidth(), shape = RoundedCornerShape(11.dp), color = if (dark) colors.surfaceContainerLow else colors.surfaceVariant) {
        Row(Modifier.padding(3.dp), horizontalArrangement = Arrangement.spacedBy(3.dp)) {
            for ((index, label) in listOf(R.string.tab_inbox, R.string.tab_projects).withIndex()) {
                val chosen = index == selected
                Surface(selected = chosen, onClick = { onSelect(index) }, modifier = Modifier.weight(1f), shape = RoundedCornerShape(8.dp),
                    color = if (!chosen) Color.Transparent else if (dark) colors.surfaceContainerHigh else colors.surface,
                    contentColor = if (chosen) colors.onSurface else colors.onSurfaceVariant,
                    border = if (chosen) BorderStroke(1.dp, colors.outlineVariant) else null) {
                    Row(Modifier.height(34.dp), verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp, Alignment.CenterHorizontally)) {
                        Text(stringResource(label), style = MaterialTheme.typography.labelLarge,
                            fontWeight = if (chosen) FontWeight.SemiBold else FontWeight.Medium, maxLines = 1)
                        if (index == 0 && attention > 0) {
                            val tone = if (urgent) amber() else colors.onSurfaceVariant
                            Surface(shape = CircleShape, color = tone.copy(alpha = .16f), contentColor = tone) {
                                Text(attention.toString(), Modifier.padding(horizontal = 6.dp, vertical = 1.dp),
                                    style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold)
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun SearchField(query: String, onChange: (String) -> Unit) {
    val colors = MaterialTheme.colorScheme
    Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(10.dp), color = Color.Transparent,
        border = BorderStroke(1.dp, colors.outlineVariant)) {
        Row(Modifier.height(40.dp).padding(start = 12.dp, end = 2.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Icon(Icons.Default.Search, null, Modifier.size(16.dp), tint = colors.onSurfaceVariant)
            Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
                if (query.isEmpty()) Text(stringResource(R.string.search_chats), style = MaterialTheme.typography.bodyMedium,
                    color = colors.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
                BasicTextField(query, onChange, Modifier.fillMaxWidth(), singleLine = true,
                    textStyle = MaterialTheme.typography.bodyMedium.copy(color = colors.onSurface), cursorBrush = SolidColor(colors.onSurface))
            }
            if (query.isNotEmpty()) IconButton(onClick = { onChange("") }, Modifier.size(36.dp)) {
                Icon(Icons.Default.Close, stringResource(R.string.dismiss), Modifier.size(16.dp), tint = colors.onSurfaceVariant)
            }
        }
    }
}

/** A provider filter with the number of chats it would show. */
@Composable
private fun FilterPill(label: String, count: Int, chosen: Boolean, provider: Provider?, onClick: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    Surface(selected = chosen, onClick = onClick, shape = CircleShape, color = if (chosen) colors.surfaceVariant else Color.Transparent,
        border = BorderStroke(1.dp, if (chosen) colors.outline else colors.outlineVariant)) {
        Row(Modifier.heightIn(min = 30.dp).padding(horizontal = 11.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            if (provider != null) BrandDot(provider)
            Text(label, style = MaterialTheme.typography.labelMedium, fontWeight = if (chosen) FontWeight.SemiBold else FontWeight.Medium,
                color = if (chosen) colors.onSurface else colors.onSurfaceVariant, maxLines = 1)
            Text(count.toString(), style = MaterialTheme.typography.labelSmall, color = colors.onSurfaceVariant, maxLines = 1)
        }
    }
}

/** A section's name in its state colour, with how many rows follow. [status] is null for the plain recent list. */
@Composable
private fun SectionHeader(@StringRes title: Int, count: Int, status: AgentInboxStatus?, dark: Boolean) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    Row(Modifier.fillMaxWidth().padding(start = 4.dp, end = 4.dp, top = 18.dp, bottom = 8.dp), verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        if (status != null) Surface(Modifier.size(8.dp), shape = CircleShape, color = StatusColors.of(status)) {}
        Text(stringResource(title), style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold,
            color = status?.let { StatusColors.ink(it, dark) } ?: muted)
        Text(count.toString(), style = MaterialTheme.typography.labelSmall, color = muted)
    }
}

/** A live thread that wants a look: waiting on an approval, running, or just finished. */
@Composable
private fun AgentCard(
    thread: HarnessThreadSummary, status: AgentInboxStatus, dark: Boolean, modifier: Modifier = Modifier, onOpen: () -> Unit, onApprove: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val tone = StatusColors.of(status)
    val urgent = status == AgentInboxStatus.NeedsYou
    Surface(onClick = onOpen, modifier = modifier.fillMaxWidth(), shape = RoundedCornerShape(14.dp), color = colors.surface,
        border = BorderStroke(1.dp, if (urgent) tone.copy(alpha = .5f) else colors.outlineVariant)) {
        Row(Modifier.drawBehind { if (urgent) drawRect(tone.copy(alpha = .07f)) }.padding(start = 14.dp, end = 12.dp, top = 12.dp, bottom = 12.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            ProviderEmblem(thread.provider, size = 28.dp, dark = dark)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(displayTitle(thread.title), style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                    PulseDot(tone, active = status == AgentInboxStatus.Working)
                    val pending = thread.pendingApprovalCount
                    Text(when {
                        urgent && pending > 0uL -> statusBadgeLabel(status) + " " + pending
                        status == AgentInboxStatus.Working -> threadStatusLabel(thread.status) ?: statusBadgeLabel(status)
                        else -> statusBadgeLabel(status)
                    }, style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold, color = StatusColors.ink(status, dark), maxLines = 1)
                    val meta = listOfNotNull(projectName(thread.cwd), remember(thread.updatedAt) { relativeTime(thread.updatedAt) })
                        .joinToString(" · ")
                    if (meta.isNotEmpty()) Text("· $meta", Modifier.weight(1f, fill = false), style = MaterialTheme.typography.labelSmall,
                        color = colors.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                InboxRules.worktreeBadge(thread.cwd)?.let { WorktreeBadge(it) }
            }
            // One tap opens the chat with its approval sheet already up.
            if (urgent) Button(onClick = onApprove, shape = RoundedCornerShape(10.dp), modifier = Modifier.heightIn(min = 36.dp),
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                colors = ButtonDefaults.buttonColors(containerColor = StatusColors.NeedsYou, contentColor = Color(0xFF111318))) {
                Text(stringResource(R.string.inbox_approve_now), style = MaterialTheme.typography.labelLarge, maxLines = 1)
            }
        }
    }
}

/** The worktree a chat runs in, by its slug. */
@Composable
private fun WorktreeBadge(slug: String) {
    val ink = StatusColors.ink(AgentInboxStatus.DoneUnread, isSystemInDarkTheme())
    Surface(shape = RoundedCornerShape(6.dp), color = ink.copy(alpha = .12f), contentColor = ink) {
        Text("🌿 $slug", Modifier.widthIn(max = 148.dp).padding(horizontal = 6.dp, vertical = 1.dp), style = MaterialTheme.typography.labelSmall,
            fontFamily = FontFamily.Monospace, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

internal val ColorScheme.recentChatPreviewColor get() = onSurfaceVariant

/** A compact chat row: an idle live thread or an archived Mac session. */
@Composable
private fun ChatRow(
    provider: Provider?, title: String, project: String?, time: String?, modifier: Modifier = Modifier, snippet: String? = null,
    desktopOnly: Boolean = false, worktree: String? = null, status: AgentInboxStatus? = null, enabled: Boolean = true,
    opening: Boolean = false, problem: String? = null, trailing: (@Composable () -> Unit)? = null, onOpen: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val muted = colors.onSurfaceVariant
    Surface(onClick = onOpen, enabled = enabled, modifier = modifier.fillMaxWidth(), shape = RoundedCornerShape(10.dp), color = Color.Transparent) {
        Row(Modifier.padding(start = 6.dp, end = if (trailing == null) 6.dp else 0.dp, top = 9.dp, bottom = 9.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            if (provider != null) ProviderEmblem(provider, size = 22.dp) else Spacer(Modifier.size(22.dp))
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(displayTitle(title), Modifier.weight(1f, fill = false), style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Medium, maxLines = 1, overflow = TextOverflow.Ellipsis,
                        color = colors.onSurface.copy(alpha = if (enabled || opening) 1f else .5f))
                    // The desktop app's own chat: it opens as a transcript and continues in a new CLI chat.
                    if (desktopOnly) Pill(stringResource(R.string.desktop_only_badge), muted)
                }
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                    if (status != null && status != AgentInboxStatus.Idle) {
                        PulseDot(StatusColors.of(status), active = status == AgentInboxStatus.Working)
                        Text(statusBadgeLabel(status), style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold,
                            color = StatusColors.ink(status, isSystemInDarkTheme()), maxLines = 1)
                    }
                    val meta = listOfNotNull(project, remember(time) { relativeTime(time) }).joinToString(" · ")
                    if (meta.isNotEmpty()) Text(meta, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.labelSmall,
                        color = muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    if (worktree != null) WorktreeBadge(worktree)
                }
                when {
                    opening -> {
                        Text(stringResource(R.string.opening_chat), style = MaterialTheme.typography.labelSmall, color = muted)
                        LinearProgressIndicator(Modifier.fillMaxWidth().padding(top = 2.dp))
                    }
                    problem != null -> Text(errorText(problem), style = MaterialTheme.typography.labelSmall, color = colors.error)
                    snippet != null -> Text(snippet, style = MaterialTheme.typography.bodySmall, maxLines = 1,
                        overflow = TextOverflow.Ellipsis, color = colors.recentChatPreviewColor)
                }
            }
            trailing?.invoke()
        }
    }
}

/** An archived Mac session. Its row carries the progress, or the refusal, of the resume it was tapped for. */
@Composable
private fun RecentChatRow(
    row: RemoteRecentSession, studio: NocapViewModel, refused: CommandAckState?, allowWrite: Boolean, modifier: Modifier = Modifier,
    showProject: Boolean = true, onOpen: () -> Unit,
) {
    val target = studio.resumeTarget == row.rowKey
    // A transcript opens without a command, so only a resume waits for the one in flight.
    ChatRow(row.providerKind, row.title, DrawerRules.projectLabel(row).takeIf { showProject }, row.updatedAt, modifier,
        snippet = remember(row.preview) { row.preview?.lineSequence()?.firstOrNull { it.isNotBlank() }?.trim() },
        desktopOnly = !row.cliResumable, worktree = InboxRules.worktreeBadge(row.cwd),
        enabled = row.providerKind != null && (!allowWrite || !row.cliResumable || !studio.commandPending), opening = target && studio.opening,
        problem = refused?.takeIf { target }?.let { it.error ?: stringResource(R.string.command_declined) }, onOpen = onOpen)
}

/** Closing ends the live thread only; the session stays in the Mac's history. */
@Composable
private fun CloseAction(closing: Boolean, enabled: Boolean, onClose: () -> Unit) {
    if (closing) Box(Modifier.size(40.dp), contentAlignment = Alignment.Center) {
        CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
    } else IconButton(onClick = onClose, enabled = enabled, modifier = Modifier.size(40.dp)) {
        Icon(Icons.Default.Close, stringResource(R.string.close_chat), Modifier.size(16.dp))
    }
}

/** A project and its rolled-up state. A tap lists its chats from every provider; + starts one in its folder. */
@Composable
private fun ProjectCard(
    group: ProjectGroup, expanded: Boolean, canWrite: Boolean, modifier: Modifier = Modifier, onToggle: () -> Unit, onNew: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val muted = colors.onSurfaceVariant
    val dark = isSystemInDarkTheme()
    Surface(onClick = onToggle, modifier = modifier.fillMaxWidth(), shape = RoundedCornerShape(14.dp), color = colors.surface,
        border = BorderStroke(1.dp, colors.outlineVariant)) {
        Row(Modifier.padding(start = 14.dp, end = 10.dp, top = 8.dp, bottom = 8.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Icon(Icons.Outlined.Folder, null, Modifier.size(20.dp), tint = muted)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(group.name.ifEmpty { stringResource(R.string.project_other) }, Modifier.weight(1f, fill = false),
                        style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    PulseDot(StatusColors.of(group.status), active = group.status == AgentInboxStatus.Working)
                }
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                    for (provider in Provider.entries) if (provider in group.providers) BrandDot(provider)
                    Text(stringResource(R.string.project_chats_count, group.liveThreads.size + group.recentSessions.size),
                        style = MaterialTheme.typography.labelSmall, color = muted, maxLines = 1)
                    if (group.status != AgentInboxStatus.Idle) Text("· " + statusBadgeLabel(group.status),
                        style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold,
                        color = StatusColors.ink(group.status, dark), maxLines = 1)
                }
            }
            IconButton(onClick = onNew, modifier = Modifier.size(40.dp).alpha(if (canWrite) 1f else .4f)) {
                Icon(Icons.Default.Add, stringResource(R.string.new_chat), Modifier.size(20.dp))
            }
            Icon(if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore, null, Modifier.size(18.dp), tint = muted)
        }
    }
}

@Composable
private fun EmptyHome(online: Boolean) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    Column(Modifier.fillMaxWidth().padding(start = 24.dp, end = 24.dp, top = 72.dp), horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Icon(Icons.Outlined.Inbox, null, Modifier.size(28.dp), tint = muted.copy(alpha = .7f))
        Text(stringResource(if (online) R.string.inbox_empty_title else R.string.empty_offline_title),
            style = MaterialTheme.typography.titleMedium, textAlign = TextAlign.Center)
        Text(stringResource(if (online) R.string.inbox_empty_body else R.string.empty_offline_body), style = MaterialTheme.typography.bodyMedium,
            color = muted, textAlign = TextAlign.Center)
    }
}

@Composable
private fun ProblemBanner(problem: String, onDismiss: () -> Unit) {
    Surface(Modifier.fillMaxWidth(), color = MaterialTheme.colorScheme.errorContainer, contentColor = MaterialTheme.colorScheme.onErrorContainer) {
        Row(Modifier.padding(start = 16.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(errorText(problem), Modifier.weight(1f).padding(vertical = 6.dp), style = MaterialTheme.typography.bodySmall)
            IconButton(onClick = onDismiss) { Icon(Icons.Default.Close, stringResource(R.string.dismiss), Modifier.size(18.dp)) }
        }
    }
}

@Composable
private fun UpdateNotice(connection: ConnectionStatus) {
    Notice(listOfNotNull(stringResource(R.string.update_required_detail), connection.message).joinToString("\n"), amber())
}

/** Why the + buttons are off and a tap on a Mac session will not resume it. */
@Composable
private fun ReadOnlyHint() {
    Row(Modifier.fillMaxWidth().padding(start = 20.dp, end = 20.dp, top = 8.dp), verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Icon(Icons.Default.Lock, null, Modifier.size(16.dp), tint = amber())
        Text(stringResource(R.string.read_only_hint), color = amber(), style = MaterialTheme.typography.bodySmall)
    }
}

/** Shown when the Mac's address looks dead: a rotated Cloudflare tunnel never comes back at the old one. */
@Composable
private fun RepairBanner(onScan: () -> Unit) {
    Surface(Modifier.fillMaxWidth(), color = amber().copy(alpha = .16f), contentColor = MaterialTheme.colorScheme.onBackground) {
        Row(Modifier.padding(horizontal = 12.dp, vertical = 8.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Text(stringResource(R.string.repair_banner_title), Modifier.weight(1f), style = MaterialTheme.typography.bodySmall)
            RescanButton(onScan)
        }
    }
}

@Composable
private fun RescanButton(onScan: () -> Unit, modifier: Modifier = Modifier) {
    Button(onClick = onScan, modifier = modifier) {
        Icon(Icons.Default.QrCodeScanner, null, Modifier.size(18.dp))
        Spacer(Modifier.width(6.dp))
        Text(stringResource(R.string.repair_banner_action), maxLines = 1)
    }
}

@Composable
private fun OpeningBar() {
    Column(Modifier.fillMaxWidth()) {
        LinearProgressIndicator(Modifier.fillMaxWidth())
        Text(stringResource(R.string.opening_chat), Modifier.padding(horizontal = 12.dp, vertical = 5.dp),
            style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
private fun PreviewStatusLine(row: RemoteRecentSession, skin: ProviderChatSkin) {
    val tone = if (skin.accentInk == skin.ink) skin.inkMuted else skin.accentInk
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(skin.provider.label, color = tone, style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold)
        if (!row.cliResumable) Text(stringResource(R.string.desktop_only_badge), color = skin.inkMuted, style = MaterialTheme.typography.labelSmall)
    }
}

/**
 * A Mac session read as it was left, with no thread behind it. Antigravity's
 * desktop chats cannot be resumed by its CLI, so the one action here starts a
 * new CLI chat that carries this one's context.
 */
@Composable
private fun ColumnScope.SessionPreview(
    source: RemoteRecentSession, provider: Provider, transcript: RemoteSessionTranscript?, error: String?, skin: ProviderChatSkin,
    allowWrite: Boolean, canWrite: Boolean, onRetry: () -> Unit, onContinue: (RemoteSessionTranscript) -> Unit,
) {
    if (!(transcript?.cliResumable ?: source.cliResumable)) Notice(stringResource(R.string.desktop_only_banner), skin.accentInk)
    // Item ids key the list, and a repeated key crashes it.
    val snapshot = remember(transcript) {
        transcript?.takeIf { it.items.isNotEmpty() }?.let {
            ThreadSnapshot(HarnessThreadSummary(threadId = "preview:" + it.id, provider = provider, title = it.title, cwd = it.cwd,
                status = "idle", settings = provider.defaultSettings(), epoch = "preview", lastSeq = 0uL, updatedAt = ""),
                items = it.items.distinctBy { item -> item.id }, epoch = "preview", seq = 0uL)
        }
    }
    when {
        snapshot != null -> ChatCanvas(snapshot, skin, Modifier.weight(1f))
        // Still loading: the canvas shows the provider's mark and a waiting line.
        transcript == null && error == null -> ChatCanvas(null, skin, Modifier.weight(1f))
        else -> Column(Modifier.weight(1f).fillMaxWidth().padding(24.dp), horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp, Alignment.CenterVertically)) {
            ProviderEmblem(provider, size = 44.dp, dark = skin.dark)
            if (error != null) {
                Text(errorText(error), color = skin.inkMuted, style = MaterialTheme.typography.bodyMedium, textAlign = TextAlign.Center)
                IconButton(onClick = onRetry) { Icon(Icons.Default.Refresh, stringResource(R.string.reconnect), tint = skin.accentInk) }
            }
        }
    }
    Column(Modifier.fillMaxWidth().padding(start = 12.dp, end = 12.dp, top = 6.dp, bottom = 10.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp), horizontalAlignment = Alignment.CenterHorizontally) {
        if (!allowWrite) Text(stringResource(R.string.read_only_hint), color = amber(), style = MaterialTheme.typography.bodySmall)
        // Only the session's id is sent, so continuing works even when the transcript could not be shown.
        Button(enabled = canWrite, shape = skin.buttonShape, modifier = Modifier.widthIn(max = 420.dp).fillMaxWidth().heightIn(min = 52.dp),
            onClick = {
                onContinue(transcript ?: RemoteSessionTranscript(source.id, provider, source.title, source.cwd, source.project,
                    source.cliResumable))
            }) {
            Icon(Icons.AutoMirrored.Filled.ArrowForward, null, Modifier.size(18.dp))
            Spacer(Modifier.width(8.dp))
            Text(stringResource(R.string.continue_in_cli), style = MaterialTheme.typography.titleSmall, maxLines = 1,
                overflow = TextOverflow.Ellipsis)
        }
    }
}

@Composable
private fun Notice(text: String, color: Color) {
    Surface(Modifier.fillMaxWidth(), color = color.copy(alpha = .16f), contentColor = color) {
        Text(text, Modifier.padding(horizontal = 12.dp, vertical = 10.dp), style = MaterialTheme.typography.bodySmall)
    }
}

/**
 * Provider name with a live status: a spinner while the agent is working, a word
 * otherwise. The emblem beside the title already carries the brand, so the name
 * is set in the skin's readable accent (plain grey for monochrome Codex).
 */
@Composable
internal fun ThreadStatusLine(thread: HarnessThreadSummary, skin: ProviderChatSkin, usage: TurnTokenUsage?) {
    val tone = if (skin.accentInk == skin.ink) skin.inkMuted else skin.accentInk
    Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(start = 16.dp, end = 12.dp, bottom = 5.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(thread.provider.label, color = tone, style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold)
        if (isRunningStatus(thread.status)) {
            CircularProgressIndicator(Modifier.size(10.dp), strokeWidth = 1.5.dp, color = tone)
        }
        threadStatusLabel(thread.status)?.let {
            Text(it, style = MaterialTheme.typography.labelSmall, color = when (thread.status.lowercase()) {
                "needs_approval" -> amber()
                "error" -> MaterialTheme.colorScheme.error
                else -> skin.inkMuted
            })
        }
        val totalTokens = usage?.totalTokens ?: 0uL
        if (totalTokens > 0uL) {
            val tokens = when {
                totalTokens >= 1_000_000_000uL -> stringResource(R.string.tokens_billions, totalTokens.toDouble() / 1e9)
                totalTokens >= 1_000_000uL -> stringResource(R.string.tokens_millions, totalTokens.toDouble() / 1e6)
                totalTokens >= 1_000uL -> stringResource(R.string.tokens_thousands, totalTokens.toDouble() / 1e3)
                else -> stringResource(R.string.tokens_units, totalTokens.toInt())
            }
            // Codex reports its model's context window, so its count also reads as a share of it.
            val percent = TokenRules.contextPercent(totalTokens, usage?.modelContextWindow)
            Pill(if (percent != null) stringResource(R.string.tokens_context, tokens, percent) else tokens, tone)
        }
        // Claude prices each turn; the others report no cost.
        usage?.totalCostUsd?.takeIf { it.isFinite() && it >= 0.0 }?.let { Pill(stringResource(R.string.tokens_cost, it), tone) }
        InboxRules.worktreeBadge(thread.cwd)?.let { WorktreeBadge(it) }
    }
}

private fun relativeTime(timestamp: String?): String? {
    val then = timestamp?.let { runCatching { OffsetDateTime.parse(it).toInstant().toEpochMilli() }.getOrNull() } ?: return null
    return DateUtils.getRelativeTimeSpanString(then, System.currentTimeMillis(), DateUtils.MINUTE_IN_MILLIS,
        DateUtils.FORMAT_ABBREV_RELATIVE).toString()
}

@Composable
private fun ConnectionDialog(state: MobileUiState, session: SessionUi, onClose: () -> Unit, studio: NocapViewModel, onUnpair: () -> Unit) {
    val status = state.connection.status
    val effectiveAllowWrite = session.effectiveAllowWrite(state)
    val effectiveAllowApprovals = session.effectiveAllowApprovals(state)
    val needsRepair = DrawerRules.needsRepair(state.connection)
    AlertDialog(onDismissRequest = onClose, title = { Text(stringResource(R.string.connection)) }, text = {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            ConnectionPill(state.connection)
            state.endpoint?.let {
                Text(it, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            Text(stringResource(when {
                effectiveAllowWrite && effectiveAllowApprovals -> R.string.grant_chat_approvals
                effectiveAllowWrite -> R.string.grant_chat
                effectiveAllowApprovals -> R.string.grant_approvals
                else -> R.string.grant_read_only
            }), style = MaterialTheme.typography.bodyMedium)
            when (status) {
                "auth_revoked" -> Text(stringResource(R.string.revoked_detail))
                "update_required" -> Text(stringResource(R.string.update_required_detail))
                "error" -> state.connection.message?.let { Text(errorText(it), color = MaterialTheme.colorScheme.error) }
            }
            if (needsRepair) Text(stringResource(R.string.repair_banner_title), color = amber(), style = MaterialTheme.typography.bodyMedium)
            when (status) {
                "auth_revoked" -> Button(enabled = !session.busy, modifier = Modifier.fillMaxWidth(), onClick = {
                    onClose()
                    studio.logout()
                }) { Text(stringResource(R.string.pair_again)) }
                "disconnected", "error", "repair_required" -> OutlinedButton(enabled = !session.busy, modifier = Modifier.fillMaxWidth(), onClick = {
                    onClose()
                    studio.reconnect()
                }) { Text(stringResource(R.string.reconnect)) }
                "update_required" -> Unit
                else -> OutlinedButton(modifier = Modifier.fillMaxWidth(), onClick = {
                    onClose()
                    studio.disconnect()
                }) { Text(stringResource(R.string.disconnect)) }
            }
            // Replaces the pairing only once a new QR is accepted, unlike unpairing first.
            if (status !in setOf("connected", "auth_revoked", "update_required")) {
                RescanButton(modifier = Modifier.fillMaxWidth(), onScan = {
                    onClose()
                    studio.openPairing()
                })
            }
        }
    }, confirmButton = { TextButton(onClick = onClose) { Text(stringResource(R.string.close)) } },
        dismissButton = {
            TextButton(enabled = !session.busy, onClick = {
                onClose()
                onUnpair()
            }, colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error)) {
                Text(stringResource(R.string.unpair))
            }
        })
}

@Composable
private fun ConnectionPill(connection: ConnectionStatus) {
    Pill(connectionLabel(connection), when (connection.status) {
        "connected" -> Provider.Codex.accent()
        "auth_revoked", "error", "repair_required" -> MaterialTheme.colorScheme.error
        else -> amber()
    }, dot = true)
}

private fun percent(value: Double?) = value?.let { "${it.roundToInt()}%" } ?: "—"

/**
 * Cook order at a glance. Chips show `provider · plan` and never the account
 * address; a tap reveals a masked identity to tell two accounts apart. Colour
 * is always the provider's, and the account to use first carries a pill.
 */
@Composable
private fun QuotaStrip(order: List<CookOrderProjection>) {
    if (order.isEmpty()) return
    var revealed by rememberSaveable { mutableStateOf<String?>(null) }
    Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = 12.dp, vertical = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        for (quota in order.sortedBy { it.rank }) {
            val accent = quota.provider.accent()
            val brand = quota.provider.brand
            Surface(onClick = { revealed = quota.accountId.takeUnless { it == revealed } }, shape = MaterialTheme.shapes.medium,
                color = brand.copy(alpha = .10f), border = BorderStroke(1.dp, brand.copy(alpha = .28f))) {
                Column(Modifier.padding(horizontal = 10.dp, vertical = 6.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text("#${quota.rank}  " + listOf(quota.provider.label, quota.tierLabel).filter { it.isNotBlank() }.joinToString(" · "),
                            color = accent, style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.Bold, maxLines = 1)
                        if (quota.rank == 1uL) Pill(stringResource(R.string.cook_first), accent)
                    }
                    Text(stringResource(R.string.quota_remaining, percent(quota.sessionRemaining), percent(quota.weeklyRemaining)),
                        style = MaterialTheme.typography.labelSmall, maxLines = 1)
                    if (revealed == quota.accountId) Text(IdentityMask.mask(quota.label), style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
                }
            }
        }
    }
}
