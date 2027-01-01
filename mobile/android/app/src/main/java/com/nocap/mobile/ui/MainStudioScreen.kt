package com.nocap.mobile.ui

import android.text.format.DateUtils
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.annotation.StringRes
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.ArrowForward
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.ExpandLess
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.outlined.Folder
import androidx.compose.material.icons.outlined.Inbox
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.compose.currentStateAsState
import androidx.lifecycle.repeatOnLifecycle
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.bots.*
import java.time.OffsetDateTime
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.flow
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject


// Titles a harness gives a thread before it has a real one. They only repeat the provider name.
private val placeholderTitles = setOf("", "openai codex", "codex", "claude code", "claude", "antigravity", "agy", "new chat", "untitled")

@Composable
private fun displayTitle(title: String) =
    if (title.trim().lowercase() in placeholderTitles) stringResource(R.string.new_chat) else title

/** The file changes of a thread's latest turn, read from whichever shape the provider reports them in. */
internal object ChangeRules {
    private val editTools = setOf("Edit", "Write", "MultiEdit", "NotebookEdit")

    /** Codex and Antigravity report a change as its own item; Claude as an Edit or Write tool call. */
    fun isChange(item: ChatItem): Boolean {
        if (unsuccessfulStatusRes(item.status) != null) return false
        if (item.kind == "diff" || item.kind == "file_change") return true
        if (item.kind != "tool_call" || (item.toolName !in editTools && item.diff.isNullOrBlank())) return false
        // Claude completes the request block before approval. Only the later result confirms the edit.
        return !ToolCallRules.awaitsResult(item.metadata)
    }

    /** The unified diff [item] contributes, or "" when it carries none. */
    fun diff(item: ChatItem): String {
        if (!isChange(item)) return ""
        val edit = if (item.kind == "tool_call" && item.toolName == "NotebookEdit") notebookFileEdit(item) else item
        return ToolCallRules.itemDiff(edit).orEmpty()
    }

    /** Title and diff of every change in the last turn that changed anything. */
    fun latestTurn(items: List<ChatItem>): List<Pair<String?, String>> {
        val patches = mutableListOf<Pair<String?, String>>()
        var turnId: String? = null
        for (item in items.asReversed()) {
            if (patches.isNotEmpty() && item.turnId != turnId) continue
            val patch = diff(item)
            if (patch.isBlank()) continue
            turnId = item.turnId
            patches += item.title to patch
        }
        return patches.asReversed()
    }

    // NotebookEdit uses notebook_path and new_source for the file path and replacement text.
    private fun notebookFileEdit(item: ChatItem): ChatItem {
        val root = item.metadata as? JsonObject ?: return item
        val input = ToolCallRules.input(root) ?: return item
        val result = root["tool_use_result"] as? JsonObject
        val path = result?.get("filePath") ?: input["file_path"] ?: input["notebook_path"] ?: return item
        val fields = input.toMutableMap()
        fields["file_path"] = path
        input["new_source"]?.let { fields.putIfAbsent("content", it) }
        return item.copy(toolName = "Edit", metadata = buildJsonObject {
            put("input", JsonObject(fields))
            if (result != null) put("tool_use_result", JsonObject(result + ("filePath" to path)))
        })
    }
}

/** Rules shared by the inbox and the project list. */
internal object DrawerRules {
    fun folderName(cwd: String?): String? = cwd?.trim()?.trimEnd('/')?.substringAfterLast('/')?.takeIf { it.isNotEmpty() }

    /** The Mac's project name, else the folder the chat ran in. */
    fun projectLabel(row: RemoteRecentSession): String? = row.project?.trim()?.takeIf { it.isNotEmpty() } ?: folderName(row.cwd)

    fun needsRepair(connection: ConnectionStatus): Boolean =
        connection.status == "repair_required" || (connection.status == "error" && connection.message == "endpoint_gone")

    @StringRes
    fun grantSummary(session: SessionUi, state: MobileUiState): Int? {
        if (state.connection.status == "auth_revoked") return null
        val write = session.effectiveAllowWrite(state)
        val approvals = session.effectiveAllowApprovals(state)
        return when {
            write && approvals -> R.string.grant_chat_approvals
            write -> R.string.grant_chat
            approvals -> R.string.grant_approvals
            else -> R.string.grant_read_only
        }
    }
}

/** The project a live thread belongs to: its folder, or the repository its worktree was cut from. */
private fun projectName(cwd: String?): String? =
    cwd?.takeIf { it.isNotBlank() }?.let { InboxRules.folderName(InboxRules.projectRoot(it)) }?.takeIf { it.isNotEmpty() }

/** What the home screen remembers while a chat is open over it. */
@Stable
private class HomeState(tab: Int = 0, query: String = "", filter: String? = null, expanded: List<String> = emptyList()) {
    /** Home link IDs remain 0 for sessions, 2 for quotas and 3 for bots. */
    var tab by mutableIntStateOf(tab)
    var query by mutableStateOf(query)
    /** A [Provider] name, or null for every provider. */
    var filter by mutableStateOf(filter)
    /** Keys of the projects whose chats are listed. */
    var expanded by mutableStateOf(expanded)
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

/** Keep the cached transcript while replay catches up, without reviving approvals the index has cleared. */
internal fun ThreadSnapshot.withApprovalHead(head: HarnessThreadSummary): ThreadSnapshot =
    if (epoch == head.epoch && thread.threadId == head.threadId && seq < head.lastSeq &&
        head.pendingApprovalCount == 0uL && pendingApprovals.isNotEmpty()
    ) copy(pendingApprovals = emptyList()) else this

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun MainStudioScreen(state: MobileUiState, session: SessionUi, studio: NocapViewModel) {
    val chatStates = rememberSaveableStateHolder()
    val deliveryProblems by remember(state.threads, studio) {
        val rows = state.threads
        derivedStateOf {
            buildMap {
                for (row in rows) studio.commandFor("composer:" + row.threadId)
                    .deliveryProblem(studio.dismissedSend(row.threadId))?.let { put(row.threadId, it) }
            }
        }
    }
    val status = state.connection.status
    val online = status == "connected"
    val effectiveAllowWrite = session.effectiveAllowWrite(state)
    val effectiveAllowApprovals = session.effectiveAllowApprovals(state)
    val canWrite = online && effectiveAllowWrite && !studio.commandPending
    val canApprove = online && effectiveAllowApprovals && !studio.commandPending
    // The inbox is home. A chat, or a read-only transcript of a Mac session, opens over it and Back returns to it.
    val preview = session.previewSource?.takeUnless { session.homeVisible }?.let { opened ->
        state.recentSessions.firstOrNull { it.rowKey == opened.rowKey && it.revision >= opened.revision } ?: opened
    }
    val previewProvider = preview?.providerKind
    val side = studio.sideChat
    val mainId = side?.parent?.threadId ?: state.selectedThreadId
    val selectedSnapshot = state.activeSnapshot?.takeIf { it.thread.threadId == mainId } ?: side?.parentSnapshot
    val linkedThread = if (session.homeVisible) null else state.findLiveThread(mainId, selectedSnapshot, side?.parent)
    val thread = linkedThread?.takeIf { preview == null }
    val snapshot = thread?.let { head -> selectedSnapshot?.takeIf { it.epoch == head.epoch }?.withApprovalHead(head) }
    val rememberedMacSession = linkedThread?.let(studio::rememberedSessionFor)
    val matchingMacSession = remember(linkedThread, state.recentSessions, rememberedMacSession) {
        linkedThread?.let { t ->
            state.recentSessions.firstOrNull { listOf(t).liveThreadFor(it) != null }
                ?: rememberedMacSession
        }
    }
    val macKey = if (linkedThread?.status == "idle" && matchingMacSession != null)
        MacSessionWatch(linkedThread.provider, matchingMacSession.id, linkedThread.threadId, linkedThread.epoch) else null
    LaunchedEffect(studio, linkedThread?.threadId, linkedThread?.epoch, linkedThread?.status, linkedThread?.provider, matchingMacSession?.id) {
        studio.watchExternalMacSession(macKey)
    }
    DisposableEffect(studio) { onDispose { studio.watchExternalMacSession(null) } }
    val watched = state.watchedSession
    val previewTranscript = freshestMacTranscript(
        watched?.takeIf { preview != null && it.provider == previewProvider && it.id == preview.id },
        session.previewTranscript, state.watchedSessionEnded,
    )
    val syncedMac = freshestMacTranscript(
        watched?.takeIf { macKey != null && it.provider == macKey.provider && it.id == macKey.sessionId },
        session.syncedMacTranscript?.takeIf { macKey != null && session.syncedMacKey == macKey }, state.watchedSessionEnded,
    )
    // The live chat can hide its preview row. Keep checking the same Mac session as new items arrive.
    val source = preview ?: matchingMacSession
    val queueDraft = source?.let(studio::queueDraft)
    if (source != null && queueDraft != null) {
        val transcript = if (preview != null) previewTranscript else syncedMac
        val pending = queueDraft.openQueue
        LaunchedEffect(queueDraft, thread?.threadId, pending, transcript.takeIf { pending != null }) {
            if (transcript != null && transcript.id == source.id && transcript.provider == source.providerKind) {
                queueDraft.reconcileQueue(transcript.items)
            }
            if (thread != null) studio.movePreviewDraft(source, thread.threadId)
        }
    }
    val externalMacWorking = thread?.status == "idle" && resolveMacLiveness(matchingMacSession, syncedMac)
    val externalMacActivity = if (externalMacWorking) resolveMacActivity(matchingMacSession, syncedMac) else null
    val displaySnapshot = remember(snapshot, syncedMac, thread) {
        if (thread == null || snapshot == null) null else {
            val current = if (snapshot.thread == thread) snapshot else snapshot.copy(thread = thread)
            if (syncedMac != null && thread.status == "idle" && syncedMac.items.isNotEmpty()) current.withMacHistory(syncedMac)
            else current
        }
    }
    // Until the Mac confirms a selection, and once an open chat is closed, the inbox stays on screen.
    val detail = previewProvider != null || thread != null
    val capability = state.capabilities.find { it.provider == thread?.provider }
    val dark = isSystemInDarkTheme()
    val skin = (previewProvider ?: thread?.provider)?.let { remember(it, dark) { providerChatSkin(it, dark) } }
    val neutral = MaterialTheme.colorScheme
    val chatColors = remember(skin, neutral) { skin?.colorScheme(neutral) ?: neutral }
    var newChat by rememberSaveable(studio.linkVersion) { mutableStateOf(false) }
    // After replacement the new pairing may be read-only, with no way to open New Chat.
    LaunchedEffect(session.newChatDraft) { if (session.newChatDraft != null) newChat = true }
    // The project folder the new chat was asked for, or null to let the dialog pick the newest one.
    var newChatCwd by rememberSaveable { mutableStateOf<String?>(null) }
    var newChatProvider by rememberSaveable { mutableStateOf<Provider?>(null) }
    // Keep an unsent prompt local to this Mac across a conflict or a notification tap.
    var conflictDraft by remember(session.pairedProfile, session.pairedDeviceId) { mutableStateOf<NewChatDraft?>(null) }
    val openConflict: (WorkspaceTarget) -> Unit = { target ->
        target.thread?.let { studio.openAttention(it) }
        target.session?.let { studio.openSessionPreview(it) }
    }
    var preferences by rememberSaveable(studio.linkVersion) { mutableStateOf(false) }
    var confirmUnpair by rememberSaveable(studio.linkVersion) { mutableStateOf(false) }
    var showDiff by rememberSaveable(thread?.threadId, studio.linkVersion) { mutableStateOf(false) }
    var switcher by remember(thread?.threadId, preview?.rowKey, studio.linkVersion) { mutableStateOf(false) }
    val relaySource = when {
        thread != null -> RemoteRelayPreviewReq(sourceThreadId = thread.threadId, sourceProvider = thread.provider)
        preview != null && previewProvider != null -> RemoteRelayPreviewReq(sourceProvider = previewProvider, sourceSessionId = preview.id)
        else -> null
    }
    val relay = studio.relay?.takeIf { it.source == relaySource }
    val openRelay = { if (relaySource != null) studio.previewRelayHandoff(relaySource) }
    val review = studio.review?.takeIf { it.threadId == thread?.threadId }
    // Held here, above the screen switch, so the inbox is as it was left on the way back.
    val home = rememberSaveable(saver = HomeState.Saver) { HomeState() }
    val context = LocalContext.current
    val listPrefs = remember(context) { context.getSharedPreferences("nocap_session_list", android.content.Context.MODE_PRIVATE) }
    var view by remember { mutableStateOf(SessionView.restore(listPrefs.getString("view", null))) }
    val chooseView: (SessionView) -> Unit = {
        view = it
        listPrefs.edit().putString("view", it.name).apply()
    }
    val inboxList = rememberLazyListState()
    val recentList = rememberLazyListState()
    val projectList = rememberLazyListState()
    val quotasList = rememberLazyListState()
    val botsList = rememberLazyListState()
    val botsController = rememberBotsController(studio, state, session)
    LaunchedEffect(studio.requestedHomeTabVersion) {
        val version = studio.requestedHomeTabVersion
        if (version > 0) {
            home.tab = studio.requestedHomeTab
            if (home.tab == 0) view = SessionView.Status
            studio.consumeRequestedHomeTab(version)
        }
    }
    val approvals = snapshot?.pendingApprovals.orEmpty()
    var showApprovals by rememberSaveable(thread?.threadId, studio.linkVersion) { mutableStateOf(false) }
    // A stale notification can leave this chat selected. Only an explicit review should reopen its dismissed request.
    var lastAutoShownApprovalId by rememberSaveable(thread?.threadId) { mutableStateOf<String?>(null) }
    val waitingForApproval = studio.approvalNavigation.waiting
    val chatOpen = !session.homeVisible && preview == null && !switcher && relay == null && !waitingForApproval
    LaunchedEffect(thread?.threadId, approvals.firstOrNull()?.approvalId, chatOpen, effectiveAllowApprovals) {
        val headId = approvals.firstOrNull()?.approvalId
        if (approvals.isEmpty()) {
            lastAutoShownApprovalId = null
        } else if (headId != null && headId != lastAutoShownApprovalId && chatOpen && effectiveAllowApprovals) {
            lastAutoShownApprovalId = headId
            showApprovals = true
        }
    }
    val submittedApproval = studio.submittedApproval?.takeIf { it.threadId == thread?.threadId }
    val approvalAck = studio.commandFor("approval")?.ack
    val showApproval = !waitingForApproval && thread != null && (showApprovals || review != null) && snapshot != null &&
        (approvals.isNotEmpty() || thread.pendingApprovalCount == 0uL || submittedApproval != null)
    // Don't pause just because approval is pending: only an actual sheet covers the chat.
    val approvalsUpToDate = thread != null && studio.approvalNavigation.upToDate(state, thread.threadId)
    val approvalSheetVisible = showApproval &&
        !ApprovalChoices(approvals, null, submittedApproval, approvalAck).finished(approvalsUpToDate)
    val sideSheetVisible = side != null && !side.returning
    val goHome: () -> Unit = {
        studio.showHome()
    }
    BackHandler(enabled = detail, onBack = goHome)

    val opening = studio.opening
    // Codex reports one diff per turn. Claude and Antigravity report edits as items (Claude as
    // Edit/Write tool calls), so the latest turn's items stand in when there is no turn diff.
    val items = if (preview != null) previewTranscript?.items.orEmpty() else displaySnapshot?.items.orEmpty()
    val rejected = state.lastCommandAck?.takeUnless { it.ok }
    val turnError = thread?.let { current ->
        current.lastError ?: studio.commandFor("composer:${current.threadId}")?.ack?.takeUnless { it.ok }?.error
            ?: rejected?.takeIf { it.threadId == current.threadId }?.error
            ?: state.lastError?.takeIf { current.status == "error" }
    }
    val quotaFailure = remember(items, turnError, snapshot?.rateLimit, thread?.status) {
        RateLimitRules.failedTurn(items, turnError) ||
            (thread?.status == "error" && snapshot?.rateLimit?.status in setOf("rejected", "blocked"))
    }
    val switched = quotaFailure && snapshot?.accountSwitched == true
    val changes = remember(items) { items.filter(ChangeRules::isChange) }
    val diffs = remember(snapshot?.latestDiff, changes) {
        val turnDiff = snapshot?.latestDiff?.takeIf { it.isNotBlank() }
        if (turnDiff != null) listOf<Pair<String?, String>>(null to turnDiff) else ChangeRules.latestTurn(changes)
    }
    val changedLines = remember(diffs) { diffs.sumOf { DiffRules.summarize(it.second).changed } }
    val workspaces = remember(state.recentCwds, state.threads, state.recentSessions) {
        WorkspaceRules.merge(state.recentCwds, state.threads, state.recentSessions)
    }
    val quotasState = studio.quotasUi.collectAsStateWithLifecycle()
    val quotasPrivacy by remember(quotasState) { derivedStateOf { quotasState.value.privacy } }
    val recoveryState = thread?.let { current ->
        studio.recoveryStateFor(
            thread = current,
            allowWrite = effectiveAllowWrite,
            online = online,
            privacy = quotasPrivacy,
        )
    }
    val showRecoveryCard = RecoveryRules.shouldDisplayCard(thread, recoveryState)
    val recoveryMarker = thread?.let(RecoveryRules::markerFor)
    LaunchedEffect(studio, thread?.threadId, recoveryMarker, online) {
        val current = thread
        if (current != null && RecoveryRules.shouldAutoFetchContext(online, current, recoveryState)) {
            studio.loadThreadRecovery(current.threadId)
        }
    }
    val surfacedThreadError = thread?.lastError?.takeUnless { err ->
        showRecoveryCard && RecoveryRules.isInterruptedCode(err)
    }
    val declined = rejected?.let { it.error ?: stringResource(R.string.command_declined) }
    val problem = InboxRules.firstProblem(session.error, state.lastError, declined, surfacedThreadError)
        ?.takeUnless { it == studio.dismissedProblem }
    val needsRepair = DrawerRules.needsRepair(state.connection)

    AnimatedContent(detail, transitionSpec = { fadeIn(tween(180)) togetherWith fadeOut(tween(120)) }, label = "screen") { open ->
        if (!open) {
            val clock = if (home.tab == 0) remember { homeMinuteTicks() }
                .collectAsStateWithLifecycle(initialValue = System.currentTimeMillis()) else null
            CompositionLocalProvider(LocalHomeClock provides clock) {
                HomeScreen(state, session, studio, home, if (view == SessionView.Recent) recentList else inboxList,
                    projectList, quotasList, botsList, botsController, view, chooseView,
                    allowWrite = effectiveAllowWrite, canWrite = canWrite,
                    problem = problem, onConnection = { preferences = true },
                    onNewChat = { cwd ->
                        newChatProvider = null
                        newChatCwd = cwd
                        newChat = true
                    },
                    deliveryProblems = deliveryProblems)
            }
        } else if (skin == null) {
            // The chat has just closed and this side of the transition is fading out.
            Box(Modifier.fillMaxSize())
        } else MaterialTheme(colorScheme = chatColors) {
            val context = LocalContext.current
            val clipboard = LocalClipboardManager.current
            val korean = LocalConfiguration.current.locales[0].language == "ko"
            val canDraftBot = !quotasPrivacy && effectiveAllowWrite && effectiveAllowApprovals &&
                thread?.remoteShared == true && !thread.cwd.isNullOrBlank() && snapshot != null
            var botDraft by remember(thread?.threadId, thread?.provider, thread?.cwd, studio.linkVersion, quotasPrivacy) {
                mutableStateOf<ChatBotForm?>(null)
            }
            var swarmSheetTarget by remember(thread?.threadId, preview?.rowKey, studio.linkVersion) {
                mutableStateOf<Pair<Provider, String>?>(null)
            }
            val openConversationById: (String) -> Unit = { rawId ->
                val cleanId = rawId.trim()
                if (cleanId.isNotEmpty()) {
                    val liveMatch = state.threads.firstOrNull { t ->
                        t.threadId == cleanId ||
                            t.nativeResumeId == cleanId ||
                            t.cliSessions.any { it.nativeResumeId == cleanId }
                    }
                    val recentMatch = if (liveMatch == null) {
                        state.recentSessions.firstOrNull { s -> s.id == cleanId || s.resumeId == cleanId }
                    } else null
                    when {
                        liveMatch != null -> {
                            swarmSheetTarget = null
                            studio.selectThread(liveMatch.threadId)
                        }
                        recentMatch != null -> {
                            swarmSheetTarget = null
                            studio.openSessionPreview(recentMatch)
                        }
                        else -> {
                            Toast.makeText(
                                context,
                                if (korean) "대화를 찾지 못했어요: ${cleanId.take(16)}"
                                else "Conversation not found: ${cleanId.take(16)}",
                                Toast.LENGTH_SHORT,
                            ).show()
                        }
                    }
                }
            }
            val resolveSwarmTarget: () -> Pair<Provider, String>? = {
                val antigravityId = when {
                    thread?.provider == Provider.Antigravity ->
                        thread.nativeResumeId?.takeIf { it.isNotBlank() }
                            ?: matchingMacSession?.takeIf { it.providerKind == Provider.Antigravity }?.id?.takeIf { it.isNotBlank() }
                            ?: thread.threadId
                    previewProvider == Provider.Antigravity && preview != null ->
                        preview.id.ifBlank { preview.resumeId }
                    else ->
                        thread?.cliSessions?.firstOrNull {
                            it.provider == Provider.Antigravity && !it.nativeResumeId.isNullOrBlank()
                        }?.nativeResumeId
                            ?: matchingMacSession?.takeIf { it.providerKind == Provider.Antigravity }?.id?.takeIf { it.isNotBlank() }
                }
                if (!antigravityId.isNullOrBlank()) {
                    Provider.Antigravity to antigravityId
                } else {
                    val fallbackProvider = previewProvider ?: thread?.provider
                    val fallbackId = thread?.nativeResumeId?.takeIf { it.isNotBlank() }
                        ?: preview?.id?.takeIf { it.isNotBlank() }
                        ?: thread?.threadId?.takeIf { it.isNotBlank() }
                    if (fallbackProvider != null && fallbackId != null) fallbackProvider to fallbackId else null
                }
            }
            val chatLinkHandler: (ChatCustomLink) -> Unit = { link ->
                when (link) {
                    is ChatCustomLink.Swarm -> {
                        val target = resolveSwarmTarget()
                        if (target != null) {
                            swarmSheetTarget = target
                        } else {
                            Toast.makeText(
                                context,
                                if (korean) "스웜 보드를 열 수 있는 세션이 없어요."
                                else "No session available for Swarm board.",
                                Toast.LENGTH_SHORT,
                            ).show()
                        }
                    }
                    is ChatCustomLink.Conversation -> openConversationById(link.id)
                    is ChatCustomLink.File -> {
                        clipboard.setText(AnnotatedString(link.path))
                        val shortName = link.path.trimEnd('/').substringAfterLast('/').ifBlank { link.path }
                        Toast.makeText(
                            context,
                            if (korean) "경로 복사됨: $shortName" else "Copied path: $shortName",
                            Toast.LENGTH_SHORT,
                        ).show()
                    }
                }
            }
            val voice = key(thread?.threadId, preview?.rowKey) { rememberVoiceController() }
            val lastSyncedAt = studio.lastSyncedAt
            // Read only where the time is shown, so a tick does not recompose the whole chat.
            val clock = runtimeClock(state.connection, studio)
            val now by clock
            val live by remember(state.connection, lastSyncedAt, clock) {
                derivedStateOf {
                    RuntimeRules.status(state.connection, lastSyncedAt, clock.value, false, false) == RuntimeStatus.Idle
                }
            }
            val voicePaused = botDraft != null || sideSheetVisible || approvalSheetVisible || switcher || relay != null || showDiff || swarmSheetTarget != null
            LaunchedEffect(voice, voicePaused) {
                if (voicePaused) {
                    voice.commitNow()
                }
            }
            // WindowInsets.ime reads the root window's keyboard inset even inside safeDrawing padding.
            // The 48dp floor keeps a gesture or button navigation bar from reading as a keyboard.
            val density = LocalDensity.current
            val imeInsets = WindowInsets.ime
            val imeThreshold = with(density) { 48.dp.roundToPx() }
            val imeVisible by remember(imeInsets, density, imeThreshold) {
                derivedStateOf { imeInsets.getBottom(density) > imeThreshold }
            }
            CompositionLocalProvider(
                LocalChatSkin provides skin,
                LocalChatLinkHandler provides chatLinkHandler,
            ) {
                // The activity pads this screen inside the system bars. Painting past the bounds
                // carries the workspace canvas under the status and navigation bars as well.
                Scaffold(Modifier.fillMaxSize().drawBehind {
                    drawRect(skin.canvas, Offset(-size.width, -size.height), Size(size.width * 3, size.height * 3))
                }, containerColor = skin.canvas, contentColor = skin.ink, contentWindowInsets = WindowInsets(0, 0, 0, 0),
                    topBar = {
                        Column {
                            TopAppBar(
                                title = {
                                    SessionTitle(state, session, skin, deliveryProblems, displayTitle(previewTranscript?.title ?: preview?.title ?: thread?.title.orEmpty())) {
                                        switcher = true
                                    }
                                },
                                navigationIcon = {
                                    IconButton(onClick = goHome) {
                                        Icon(Icons.AutoMirrored.Filled.ArrowBack, stringResource(R.string.back_to_inbox))
                                    }
                                },
                                actions = {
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
                                    ChatActions(thread, capability, effectiveAllowWrite, canWrite, voice, studio, openRelay,
                                        onChatBot = if (canDraftBot && thread != null && snapshot != null) ({
                                            botDraft = chatBotForm(thread, snapshot.items, botsController.pairingGeneration)
                                        }) else null) { preferences = true }
                                },
                                expandedHeight = 56.dp, windowInsets = WindowInsets(0, 0, 0, 0),
                                colors = TopAppBarDefaults.topAppBarColors(containerColor = skin.topBar, scrolledContainerColor = skin.topBar,
                                    navigationIconContentColor = MaterialTheme.colorScheme.onBackground,
                                    titleContentColor = MaterialTheme.colorScheme.onBackground,
                                    actionIconContentColor = MaterialTheme.colorScheme.onBackground),
                            )
                            // The provider's accent under the bar says at a glance which AI this chat is with.
                            Box(Modifier.fillMaxWidth().height(2.dp).background(skin.accent.copy(alpha = if (skin.dark) .65f else .75f)))
                            if (thread != null) {
                                val lastUpdated = remember(thread.updatedAt, syncedMac?.updatedAt, matchingMacSession?.updatedAt) {
                                    listOfNotNull(thread.updatedAt, syncedMac?.updatedAt, matchingMacSession?.updatedAt).maxByOrNull(GroupingText::millis)
                                }
                                ChatRuntimeBanner(skin, state.connection, lastSyncedAt, now, thread = thread, items = items,
                                    plan = displaySnapshot?.latestPlan.orEmpty(), approvals = approvals,
                                    unread = thread.provider == Provider.Codex && SentTurnRules.awaitsReading(
                                        studio.draft(thread.threadId).steered, thread.activeTurnId, snapshot?.items.orEmpty()),
                                    macLive = externalMacWorking, activity = externalMacActivity, usage = snapshot?.tokenUsage,
                                    cwd = thread.cwd, lastUpdated = lastUpdated, imeVisible = imeVisible)
                            } else if (preview != null) {
                                val transcript = previewTranscript
                                ChatRuntimeBanner(skin, state.connection, lastSyncedAt, now, items = transcript?.items.orEmpty(),
                                    plan = transcript?.latestPlan.orEmpty(), macLive = resolveMacLiveness(preview, transcript),
                                    activity = resolveMacActivity(preview, transcript), cwd = transcript?.cwd ?: preview.cwd,
                                    lastUpdated = transcript?.updatedAt ?: preview.updatedAt, imeVisible = imeVisible)
                            }
                        }
                    }) { bars ->
                    Column(Modifier.fillMaxSize().padding(bars)) {
                        if (!online && status !in setOf("connecting", "reconnecting")) Row(Modifier.fillMaxWidth().padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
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
                        if (problem != null) {
                            val locked = thread?.takeIf { current ->
                                current.provider == Provider.Codex && isCodexActiveWriterError(problem) &&
                                    (current.lastError == problem || current.nativeResumeId?.let { it.isNotBlank() && it in problem } == true ||
                                        (rejected?.threadId == current.threadId && rejected.error == problem) ||
                                        studio.commandFor("composer:${current.threadId}")?.ack?.error == problem)
                            }
                            ProblemBanner(problem, onFork = if (locked != null && effectiveAllowWrite) ({
                                studio.forkLocked(locked)
                            }) else null, canFork = canWrite && locked != null && studio.draft(locked.threadId).canFork) {
                                studio.dismissError(problem, thread?.threadId)
                            }
                        }
                        voice.voiceError?.let { ProblemBanner(it, onDismiss = voice::clearError) }
                        // A new or resumed chat can take the Mac a while to start.
                        if (opening) OpeningBar()
                        if (!opening && side == null) {
                            WorkspaceConflictNotice(state, thread?.cwd ?: preview?.cwd, quotasPrivacy, thread, preview, openConflict)
                        }
                        val waiting = nextAttention(state.threads, thread?.threadId, deliveryProblems)
                        if (waiting != null && !imeVisible) {
                            val reason = waiting.attention(deliveryProblems[waiting.threadId])
                            Surface(onClick = { studio.openAttention(waiting) },
                                modifier = Modifier.fillMaxWidth(), color = amber().copy(alpha = .12f), contentColor = amber()) {
                                Text(tr("다음 확인", "Next") + " · " + reason?.label().orEmpty() + "  ›  " + displayTitle(waiting.title),
                                    Modifier.padding(12.dp), maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.labelLarge)
                            }
                        }
                        if (preview != null && previewProvider != null) {
                            key(preview.rowKey) {
                                chatStates.SaveableStateProvider("preview:" + preview.rowKey) {
                                    val draft = studio.queueDraft(preview)
                                    SessionPreview(
                                        preview, previewProvider, previewTranscript,
                                        session.previewError.takeIf { previewTranscript == null }, skin,
                                        effectiveAllowWrite, canWrite, live,
                                        privateMode = quotasPrivacy, activeWriterOnMac = session.previewActiveWriter,
                                        queueDraft = draft,
                                        queueNotice = session.previewQueueNotice,
                                        queueError = session.previewQueueError,
                                        onRetry = { studio.openSessionPreview(preview, activeWriterOnMac = session.previewActiveWriter) },
                                        onResumeInCli = { studio.resumeInCli(it) },
                                        onQueuePrompt = studio::queueSessionPrompt,
                                        onFork = { studio.forkLocked(preview) },
                                        loadAttachment = studio.attachmentFiles,
                                    ) {
                                        if (quotaFailure) RelayNotice(switched, effectiveAllowWrite, canWrite, openRelay)
                                    }
                                }
                            }
                        } else if (thread != null) {
                            Box(Modifier.weight(1f), propagateMinConstraints = true) {
                                key(thread.threadId) {
                                    ChatCanvas(displaySnapshot, skin, externalWorking = externalMacWorking, live = live, privateMode = quotasPrivacy,
                                        loadAttachment = studio.attachmentFiles)
                                }
                            }
                            if (externalMacWorking && thread.provider == Provider.Codex && effectiveAllowWrite &&
                                !isCodexActiveWriterError(problem)) {
                                TextButton(onClick = { studio.forkLocked(thread) },
                                    enabled = canWrite && studio.draft(thread.threadId).canFork,
                                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)) {
                                    Text(stringResource(R.string.codex_fork))
                                }
                            }
                            UnavailableBanner(capability)
                            if (showRecoveryCard && recoveryState != null) {
                                InterruptedRecoveryCard(
                                    state = recoveryState,
                                    skin = skin,
                                    canWrite = canWrite && !externalMacWorking,
                                    onRefresh = { studio.loadThreadRecovery(thread.threadId, force = true) },
                                    onResume = { prompt -> studio.recoverThread(thread.threadId, prompt) },
                                    onDismiss = { studio.dismissThreadRecovery(thread.threadId) },
                                )
                            }
                            if (quotaFailure) RelayNotice(switched, effectiveAllowWrite, canWrite, openRelay)
                            val liveSettings = capability?.supportsLiveSettings == true
                            chatStates.SaveableStateProvider(thread.threadId) {
                                val draft = studio.draft(thread.threadId)
                                if (queueDraft != null) QueueReview(queueDraft, draft)
                                // A snapshot settling an older send must not reset a more recent edit.
                                var nextTurnSettings by rememberSaveable(thread.threadId, thread.provider, stateSaver = providerSettingsSaver) { mutableStateOf(thread.settings) }
                                var editBase by rememberSaveable(thread.threadId, thread.provider, stateSaver = providerSettingsSaver) { mutableStateOf(thread.settings) }
                                var settingsEdited by rememberSaveable(thread.threadId, thread.provider) { mutableStateOf(false) }
                                val turnOverride = if (liveSettings) null else draft.nextTurnSettings(thread.settings, effectiveAllowApprovals,
                                    nextTurnSettings.takeIf { settingsEdited }, editBase)
                                val settings = turnOverride ?: SettingsRules.forApprovalScope(thread.settings, effectiveAllowApprovals)
                                fun editSettings(updated: ProviderSettings): Boolean {
                                    if (liveSettings) return studio.updateSettings(thread.threadId, updated)
                                    draft.replaceTurnSettings(updated, thread.settings)
                                    editBase = thread.settings
                                    nextTurnSettings = updated
                                    settingsEdited = true
                                    return true
                                }
                                fun sendTurn(prompt: String, turnSettings: ProviderSettings?, attachments: List<AttachmentRef> = emptyList()): Boolean {
                                    val queued = studio.sendTurn(thread.threadId, prompt, turnSettings, attachments)
                                    if (queued) settingsEdited = false
                                    return queued
                                }
                                RequestTrail(thread, snapshot?.items.orEmpty(), studio.commandFor("composer:" + thread.threadId), draft,
                                    deliveryProblems[thread.threadId], skin, online, quotasPrivacy, studio.receiptStatus(thread.threadId)) {
                                    studio.recheckReceipt(thread.threadId)
                                }
                                Composer(thread, capability, effectiveAllowWrite, canWrite && !externalMacWorking, allowApprovals = effectiveAllowApprovals,
                                    pendingApprovals = approvals,
                                    settings = settings, turnSettings = turnOverride,
                                    rateLimit = snapshot?.rateLimit, onSendTurn = ::sendTurn, onSettings = { editSettings(it) },
                                    studio = studio, skin = skin, draft = draft, voice = voice, voiceInputPaused = voicePaused,
                                    onSteerQueued = {}, onLocalCommand = { action ->
                                        when (action) {
                                            is ChatCommand.SideChat -> studio.openSideChat(thread, action.question)
                                            is ChatCommand.Plan -> action.submitPlan(settings, ::editSettings) { p, s ->
                                                sendTurn(p, s, draft.attachments.mapNotNull { it.toRef() })
                                            }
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
                                    }, imeVisible = imeVisible)
                                if (side != null && !side.returning) {
                                    SideChatBottomSheet(side, state, studio, skin, canWrite, lastSyncedAt, now, live, quotasPrivacy) { reply ->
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
                if (switcher) SessionSwitcher(state, session, studio, skin, view, chooseView, deliveryProblems) { switcher = false }
                if (relay != null) RelayHandoffSheet(relay, skin, canWrite, openRelay, studio::dismissRelayHandoff,
                    studio::continueRelayHandoff, studio::editRelayDraft)
                botDraft?.let { draft ->
                    ChatBotDialog(draft, thread?.cwd.orEmpty(), botsController, online && canDraftBot, thread?.epoch) { botDraft = null }
                }
                if (showDiff) DiffBottomSheet(diffs, skin) { showDiff = false }
                swarmSheetTarget?.let { (swarmProvider, swarmSessionId) ->
                    SwarmBoardBottomSheet(
                        sessionId = swarmSessionId,
                        provider = swarmProvider,
                        skin = skin,
                        studio = studio,
                        onOpenConversation = openConversationById,
                        onDismiss = { swarmSheetTarget = null },
                    )
                }
                if (showApproval) {
                    key(thread?.threadId, review, studio.linkVersion) {
                        ApprovalBottomSheet(approvals, effectiveAllowApprovals, canApprove && approvalsUpToDate, onDismiss = {
                            showApprovals = false
                            studio.closeApproval()
                        }, submitted = submittedApproval, ack = approvalAck, skin = skin, initialApprovalId = review?.approvalId,
                            workspace = thread?.cwd, upToDate = approvalsUpToDate, onResolve = studio::resolveApproval)
                    }
                }
            }
        }
    }

    if (newChat) {
        val openedAtLink = studio.linkVersion
        val resumed = conflictDraft?.takeIf { (newChatCwd == null || newChatCwd == it.cwd) &&
            (newChatProvider == null || newChatProvider == it.provider) }
        NewThreadDialog(state.capabilities, state.cookOrder, workspaces, newChatProvider, canWrite, studio.createAck, {
            if (resumed != null) conflictDraft = null
            studio.leaveCreate()
            newChat = false
        },
            studio::createThread, allowApprovals = effectiveAllowApprovals, opening = opening, initialCwd = newChatCwd, queueError = state.lastError,
            uncertain = studio.createUncertain, draft = session.newChatDraft ?: resumed, onLeave = { draft ->
                if (openedAtLink != studio.linkVersion) {
                    // An in-flight creation must not reappear as an unsent prompt.
                    if (draft.attemptId == null && draft.prompt.isNotEmpty()) conflictDraft = draft
                    else if (resumed != null) conflictDraft = null
                }
                studio.leavingNewChat(draft)
            },
            conflict = { draft ->
                WorkspaceConflictNotice(state, draft.cwd, quotasPrivacy) { target ->
                    conflictDraft = draft.takeIf { it.prompt.isNotEmpty() }
                    studio.leaveCreate()
                    newChat = false
                    openConflict(target)
                }
            })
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

/** Keep mobile turns intact and merge newer rich Mac transcript items & plan without dropping updates. */
internal fun ThreadSnapshot.withMacHistory(syncedMac: RemoteSessionTranscript): ThreadSnapshot {
    val macItems = syncedMac.items
    val mergedPlan = if (syncedMac.latestPlan.isNotEmpty()) syncedMac.latestPlan else latestPlan
    if (items.filter(TranscriptRules::visible).all { it.id.startsWith("hist:") }) {
        return copy(items = macItems.distinctBy { it.id }, latestPlan = mergedPlan)
    }
    fun isMessage(item: ChatItem) = item.kind == "message" && (item.role == "user" || item.role == "assistant")
    val messages = items.filter(::isMessage)
    val anchor = messages.lastOrNull()
        ?: return copy(items = macItems.distinctBy { it.id }, latestPlan = mergedPlan)
    val macIndices = macItems.indices.filter { isMessage(macItems[it]) }
    val text = anchor.text.trim()
    // The harness persists only its last 200 items. At that boundary a local occurrence
    // number cannot break ties. Prefer the closest reply time, then the later match.
    val mayBeTruncated = items.size >= 200
    val anchorTime = if (mayBeTruncated) GroupingText.millis(anchor.timestamp) else 0L
    fun distance(index: Int): Long {
        val time = GroupingText.millis(macItems[index].timestamp)
        return if (time == 0L || anchorTime == 0L) Long.MAX_VALUE else kotlin.math.abs(time - anchorTime)
    }
    fun occurrence(matchesText: (String) -> Boolean): Int {
        fun matches(item: ChatItem) = item.role == anchor.role && matchesText(item.text.trim())
        val ordinal = messages.count(::matches)
        var seen = 0
        var longest = 0
        var best = -1
        for ((position, index) in macIndices.withIndex()) {
            if (!matches(macItems[index])) continue
            seen++
            var overlap = 0
            while (overlap < position && overlap < messages.lastIndex) {
                val local = messages[messages.lastIndex - overlap - 1]
                val mac = macItems[macIndices[position - overlap - 1]]
                if (local.role != mac.role || local.text.trim() != mac.text.trim()) break
                overlap++
            }
            val betterTie = mayBeTruncated && overlap == longest && (best < 0 || distance(index) <= distance(best))
            if (overlap > longest || betterTie) {
                best = index
                longest = overlap
            }
            // Attachment notes can make an earlier reply look closer. In a complete history
            // use at least this occurrence, but still allow a stronger match later on the Mac.
            if (!mayBeTruncated && seen == ordinal) best = index
        }
        return best
    }
    val exactIdx = occurrence { it == text }
    val idx = if (exactIdx >= 0 || text.length < 24) exactIdx else {
        val prefix = text.take(120)
        occurrence { it.startsWith(prefix) }
    }
    if (idx >= 0) {
        if (idx == macItems.lastIndex) {
            return if (mergedPlan != latestPlan) copy(latestPlan = mergedPlan) else this
        }
        val tail = macItems.subList(idx + 1, macItems.size).map { item -> item.copy(id = "macsync:${item.id}") }
        return copy(items = (items + tail).distinctBy { it.id }, latestPlan = mergedPlan)
    }
    // Anchor fell outside the transcript window or formatting diverged: if Mac has newer activity, show Mac's full timeline.
    val macMillis = GroupingText.millis(syncedMac.updatedAt)
    val threadMillis = GroupingText.millis(thread.updatedAt)
    if (macMillis > threadMillis || macItems.size > items.size) {
        return copy(items = macItems.distinctBy { it.id }, latestPlan = mergedPlan)
    }
    return this
}

@Composable
private fun ChatActions(
    thread: HarnessThreadSummary?, capability: ProviderCapabilities?, allowWrite: Boolean, canWrite: Boolean,
    voice: VoiceController, studio: NocapViewModel, onRelay: () -> Unit, onChatBot: (() -> Unit)?, onConnection: () -> Unit,
) {
    val korean = LocalConfiguration.current.locales[0].language == "ko"
    var snooze by remember(thread?.threadId, thread?.epoch) { mutableStateOf(false) }
    if (snooze && thread != null && allowWrite) SessionSnoozeDialog(thread, studio, korean) { snooze = false }
    var expanded by remember(thread?.threadId) { mutableStateOf(false) }
    var showChecks by remember(thread?.threadId) { mutableStateOf(false) }
    if (showChecks && thread != null) CompletionChecks(studio, thread) { showChecks = false }
    var showSpeech by rememberSaveable { mutableStateOf(false) }
    val model = studio.koAsrDownload
    if (showSpeech) KoAsrDialog(model) { showSpeech = false }
    // An install can finish after the dialog closes. Warm only while the app is visible.
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val context = LocalContext.current.applicationContext
    LaunchedEffect(model.completed) {
        if (voice.language.useLocal(model.completed) && lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) {
            KoAsrDecoder.prewarm(context)
        }
    }
    Box {
        IconButton(onClick = { expanded = true }) {
            Icon(Icons.Default.MoreVert, stringResource(R.string.chat_actions))
        }
        DropdownMenu(expanded, onDismissRequest = { expanded = false }) {
            if (allowWrite) DropdownMenuItem(text = { Text(stringResource(R.string.relay_title)) }, enabled = canWrite,
                onClick = { expanded = false; onRelay() })
            if (allowWrite && thread != null) {
                DropdownMenuItem(text = { Text(if (korean) "나중에 알림" else "Remind me later") }, enabled = canWrite,
                    onClick = { expanded = false; snooze = true })
                if (onChatBot != null) DropdownMenuItem(text = { Text(tr("이 대화로 봇 만들기", "Create bot from chat")) },
                    enabled = canWrite, onClick = { expanded = false; onChatBot() })
                DropdownMenuItem(text = { Text(sideChatTitle(thread.provider)) },
                    enabled = canWrite && capability?.available == true,
                    onClick = { expanded = false; studio.openSideChat(thread) })
                HorizontalDivider()
                DropdownMenuItem(text = { Text(stringResource(R.string.voice_auto_send)) },
                    trailingIcon = { Switch(studio.voiceAutoSend, onCheckedChange = null, enabled = !voice.inputActive) },
                    enabled = !voice.inputActive, onClick = { studio.changeVoiceAutoSend(!studio.voiceAutoSend) })
                DropdownMenuItem(text = { Text(stringResource(R.string.koasr_title)) },
                    trailingIcon = { model.progress?.let { Text("$it%") } },
                    onClick = { expanded = false; showSpeech = true })
            }
            if (thread != null) DropdownMenuItem(text = { Text(tr("완료 조건 확인", "Completion checks")) },
                onClick = { expanded = false; showChecks = true })
            DropdownMenuItem(text = { Text(stringResource(R.string.connection_settings)) },
                onClick = { expanded = false; onConnection() })
        }
    }
}

private fun NocapViewModel.openAttention(thread: HarnessThreadSummary) {
    if (thread.attention() == AttentionReason.Approval) reviewThread(thread.threadId) else selectThread(thread.threadId)
}

/** Keep the same row identities, prompt ranks and live/archived deduplication on all three surfaces. */
internal class SessionGroups(
    state: MobileUiState,
    unread: Set<String>,
    private val query: String,
    searchHits: List<RemoteSessionSearchHit> = emptyList(),
    private val providerFilter: Provider? = null,
    knownProvidersOnly: Boolean = false,
    private val online: Boolean = true,
    private val macOnline: Boolean = online,
    private val field: SearchFieldScope = SearchFieldScope.All,
    private val deliveryProblems: Map<String, AttentionReason> = emptyMap(),
) {
    private val threads = state.threads.distinctBy { it.threadId }
    private val needle = GroupingText.fold(query)
    val hitsByThread = LinkedHashMap<String, RemoteSessionSearchHit>()
    val hitsBySession = LinkedHashMap<String, RemoteSessionSearchHit>()
    val rankByThread = LinkedHashMap<String, Int>()
    val rankBySession = LinkedHashMap<String, Int>()
    private val liveIds = HashMap<Provider, MutableSet<String>>()

    init {
        for (thread in threads) {
            val ids = liveIds.getOrPut(thread.provider) { HashSet() }
            ids.add(thread.threadId)
            thread.nativeResumeId?.let { ids.add(it) }
        }
        searchHits.forEachIndexed { index, hit ->
            fun matchThread(id: String) {
                hitsByThread.putIfAbsent(id, hit)
                rankByThread.putIfAbsent(id, index)
            }
            hit.threadId?.let(::matchThread)
            (hit.sessionKey ?: hit.session?.rowKey)?.let { key ->
                hitsBySession.putIfAbsent(key, hit)
                rankBySession.putIfAbsent(key, index)
            }
            // A resumed Mac session is displayed once, on its live thread.
            val live = hit.session?.let { threads.liveThreadFor(it) }
                ?: hit.sessionId?.let { threads.liveThreadFor(hit.provider, it) }
            live?.let { matchThread(it.threadId) }
        }
    }

    private val searchSessions = searchHits.mapNotNull { it.session }
    private val bootstrap = state.recentSessions
    private val mergedRecents = InboxRules.mergeRecents(bootstrap, searchSessions)
    private val cachedTwins = InboxRules.macActiveThreads(threads, mergedRecents)
    val twins = if (macOnline) cachedTwins else emptyMap()
    // A cached Mac turn can hide an older completion even when we cannot show it as live.
    val visibleUnread = if (macOnline) unread else unread - cachedTwins.keys
    val live = InboxRules.partition(
        InboxRules.withMacTimes(threads, mergedRecents), visibleUnread, query, providerFilter,
        macActiveThreadIds = twins.keys,
        extraMatchedThreadIds = hitsByThread.keys,
        searchRankByThreadId = rankByThread,
        online = online, field = field, deliveryProblems = deliveryProblems,
    )
    // Keep the same project names and matches as the counts, with the scoped search's ranks and latest dates.
    fun projects(workspaces: List<RecentWorkspace>, scope: SessionGroups = this) = ProjectGroupRules.build(
        threads, if (scope === this || scope.searchSessions.isEmpty()) mergedRecents
        else InboxRules.mergeRecents(bootstrap, searchSessions + scope.searchSessions),
        workspaces, visibleUnread, query, scope.providerFilter,
        extraMatchedThreadIds = hitsByThread.keys, extraMatchedSessionKeys = hitsBySession.keys,
        searchRankByThreadId = scope.rankByThread, searchRankBySessionKey = scope.rankBySession,
        online = online, macOnline = macOnline, field = field, deliveryProblems = deliveryProblems,
    )

    val archived: List<RemoteRecentSession> = mergedRecents.filter {
        (!knownProvidersOnly || it.providerKind != null) &&
            (providerFilter == null || it.providerKind == providerFilter) && !isLive(it) &&
            (needle.isEmpty() || it.rowKey in hitsBySession || field.matches(
                needle, it.title, DrawerRules.projectLabel(it), it.cwd, it.providerKind?.label ?: it.provider, it.preview, it.liveActivity,
            ))
    }.let { rows ->
        if (needle.isEmpty() || rankBySession.isEmpty()) rows
        else rows.map { Triple(rankBySession[it.rowKey] ?: Int.MAX_VALUE, GroupingText.millis(it.updatedAt), it) }
            .sortedWith(compareBy<Triple<Int, Long, RemoteRecentSession>> { it.first }.thenByDescending { it.second })
            .map { it.third }
    }
    val active = archived.filter { macOnline && it.isActive }
    val recent = archived.filterNot { macOnline && it.isActive }
    val isEmpty: Boolean get() = live.isEmpty && archived.isEmpty()

    /** Same answer as [liveThreadFor] on every thread, without rescanning them for each row. */
    private fun isLive(row: RemoteRecentSession): Boolean {
        val ids = liveIds[row.providerKind ?: return false] ?: return false
        return (row.resumeId.isNotBlank() && row.resumeId in ids) || (row.id.isNotBlank() && row.id in ids)
    }
}

@Composable
private fun SessionTitle(
    state: MobileUiState, session: SessionUi, skin: ProviderChatSkin, deliveryProblems: Map<String, AttentionReason>, title: String, onSwitch: () -> Unit,
) {
    val online = state.connection.status == "connected"
    val macOnline = InboxRules.macActivityConfirmed(state)
    val groups = remember(state.threads, state.recentSessions, session.unreadDoneIds, online, macOnline, deliveryProblems) {
        SessionGroups(state, session.unreadDoneIds, "", online = online, macOnline = macOnline, deliveryProblems = deliveryProblems)
    }
    val pending = groups.live.needsYou.size
    val working = groups.live.working.size + groups.active.size
    Row(Modifier.heightIn(min = 48.dp).clip(RoundedCornerShape(12.dp))
        .clickable(onClickLabel = stringResource(R.string.sessions), role = Role.Button, onClick = onSwitch),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        ProviderEmblem(skin.provider, size = 23.dp, dark = skin.dark)
        Text(title, Modifier.weight(1f, fill = false), maxLines = 1,
            overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleMedium,
            fontFamily = skin.titleFont, fontWeight = FontWeight.SemiBold)
        if (pending > 0) StatusPill(pending.toString(), AgentInboxStatus.NeedsYou, skin.dark, pulse = false)
        if (working > 0) StatusPill(working.toString(), AgentInboxStatus.Working, skin.dark)
        Icon(Icons.Default.ExpandMore, stringResource(R.string.sessions), Modifier.size(20.dp), tint = skin.inkMuted)
    }
}

@Composable
private fun RelayNotice(switched: Boolean, allowWrite: Boolean, canWrite: Boolean, onRelay: () -> Unit) {
    if (!switched && !allowWrite) return
    Row(Modifier.fillMaxWidth().padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
        if (switched) {
            Text(tr("계정을 바꿨습니다. 다음 메시지부터 새 계정을 씁니다.", "Account switched. Your next message uses the new account."),
                style = MaterialTheme.typography.labelMedium)
        } else {
            FilledTonalButton(onClick = onRelay, enabled = canWrite, shape = CircleShape,
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 4.dp)) {
                Text(stringResource(R.string.relay_title), style = MaterialTheme.typography.labelMedium)
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun SessionSwitcher(
    state: MobileUiState, session: SessionUi, studio: NocapViewModel, skin: ProviderChatSkin,
    view: SessionView, chooseView: (SessionView) -> Unit, deliveryProblems: Map<String, AttentionReason>, onDismiss: () -> Unit,
) {
    var query by remember { mutableStateOf("") }
    val field = studio.searchField
    val searchUi by studio.switcherSearchUi.collectAsStateWithLifecycle()
    val online = state.connection.status == "connected"
    LaunchedEffect(query, online, field, state.epoch) {
        studio.updateSwitcherSearch(if (online) query else "")
    }
    val searchLoading = online && searchUi.isSearching(query)
    val activeSearchError = searchUi.errorFor(query)
    val activeHits = remember(searchUi, query) { searchUi.hitsForQuery(query) }
    val macOnline = InboxRules.macActivityConfirmed(state)
    val groups = remember(state.threads, state.recentSessions, session.unreadDoneIds, query, activeHits, online, macOnline, field, deliveryProblems) {
        SessionGroups(state, session.unreadDoneIds, query, activeHits, knownProvidersOnly = true, online = online, macOnline = macOnline, field = field, deliveryProblems = deliveryProblems)
    }
    val sections = remember(groups, view) { if (view == SessionView.Projects) emptyList() else groups.sections(view) }
    val projects = remember(groups, view, state.recentCwds) {
        if (view == SessionView.Projects) groups.projects(state.recentCwds).filter { group ->
            group.liveThreads.isNotEmpty() || group.recentSessions.any { it.providerKind != null }
        } else emptyList()
    }
    val allowWrite = session.effectiveAllowWrite(state)
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = skin.sheet, contentColor = skin.ink) {
        Column(Modifier.fillMaxWidth().fillMaxHeight(.86f).navigationBarsPadding().imePadding().padding(horizontal = 16.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(stringResource(R.string.sessions), Modifier.weight(1f), style = MaterialTheme.typography.titleLarge, fontFamily = skin.titleFont)
                Box(Modifier.weight(1f), contentAlignment = Alignment.CenterEnd) { ComputerMenu(studio, onLeave = onDismiss) }
            }
            Spacer(Modifier.height(10.dp))
            SearchField(query, field, studio::chooseSearchField, onSubmit = { if (online) studio.updateSwitcherSearch(query, immediate = true) }) { query = it }
            if (activeSearchError != null) {
                SearchErrorStrip(activeSearchError, Modifier.padding(top = 8.dp)) { studio.retrySwitcherSearch(query) }
            }
            SessionViewTabs(view, chooseView)
            if (sections.isEmpty() && projects.isEmpty()) {
                Box(Modifier.fillMaxWidth().weight(1f), contentAlignment = Alignment.Center) {
                    if (searchLoading) SearchProgress()
                    else Text(stringResource(R.string.session_no_results), color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            } else key(view) {
                LazyColumn(Modifier.weight(1f), contentPadding = PaddingValues(bottom = 16.dp)) {
                    if (searchLoading) item(key = "searching") { SearchProgress(compact = true) }
                    val showThread: @Composable (HarnessThreadSummary, AgentInboxStatus) -> Unit = { row, status ->
                        val twin = groups.twins[row.threadId]
                        ChatRow(row.provider, row.title, projectName(row.cwd), row.updatedAt, status = status,
                            reason = row.attention(deliveryProblems[row.threadId]), macTwin = twin, macLive = row.status == "idle" && twin != null, openIdle = online,
                            searchHit = groups.hitsByThread[row.threadId], searchQuery = query,
                            trailing = if (state.selectedThreadId == row.threadId && session.previewSource == null) ({
                                Pill(stringResource(R.string.selected), skin.accentInk)
                            }) else null) {
                            onDismiss()
                            studio.openAttention(row)
                        }
                    }
                    val showMac: @Composable (RemoteRecentSession) -> Unit = { row ->
                        RecentChatRow(
                            row, studio, studio.createAck?.takeUnless { it.ok }, allowWrite, online = macOnline,
                            searchHit = groups.hitsBySession[row.rowKey], searchQuery = query,
                        ) {
                            onDismiss()
                            if (allowWrite && online) studio.resumeSession(row) else studio.openSessionPreview(row)
                        }
                    }
                    for (project in projects) {
                        item(key = "project:" + project.key) {
                            Text(project.name.ifEmpty { stringResource(R.string.project_other) },
                                Modifier.padding(top = 12.dp, bottom = 4.dp), style = MaterialTheme.typography.titleSmall)
                        }
                        items(project.liveThreads, key = { "live:" + it.threadId }) { row ->
                            showThread(row, InboxRules.statusOf(row, groups.visibleUnread, groups.twins.keys, online, deliveryProblems))
                        }
                        items(project.recentSessions.filter { it.providerKind != null }, key = { "recent:" + it.rowKey }) { showMac(it) }
                    }
                    for ((status, entries) in sections) {
                        if (status != null) item(key = "heading:$status") {
                            SectionHeader(sessionHeading(status), entries.size, status, skin.dark)
                        }
                        items(entries, key = { it.key }) { entry ->
                            when (entry) {
                                is SessionEntry.Live -> showThread(entry.thread, entry.status)
                                is SessionEntry.Mac -> showMac(entry.session)
                            }
                        }
                    }
                }
            }
        }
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
    projectList: LazyListState, quotasList: LazyListState, botsList: LazyListState, botsController: BotsController,
    view: SessionView, chooseView: (SessionView) -> Unit,
    allowWrite: Boolean, canWrite: Boolean, problem: String?, onConnection: () -> Unit,
    onNewChat: (String?) -> Unit, deliveryProblems: Map<String, AttentionReason>,
) {
    val quotasState = studio.quotasUi.collectAsStateWithLifecycle()
    val quotasPrivacy by remember(quotasState) { derivedStateOf { quotasState.value.privacy } }
    val botsUi by botsController.ui.collectAsStateWithLifecycle()
    val field = studio.searchField
    val searchUi by studio.sessionSearchUi.collectAsStateWithLifecycle()
    val context = LocalContext.current
    val dark = isSystemInDarkTheme()
    val colors = MaterialTheme.colorScheme
    val online = state.connection.status == "connected"
    val needsRepair = DrawerRules.needsRepair(state.connection)
    val unread = session.unreadDoneIds
    val filter = home.provider
    val confirmClose by studio.closeConfirmation.collectAsStateWithLifecycle()

    val searchHome = SearchQueryRules.canSearchHome(session, state.selectedThreadId)
    LaunchedEffect(home.query, filter, field, online, home.tab, searchHome, state.epoch) {
        if (home.tab == 0 && searchHome) {
            studio.updateSessionSearch(if (online) home.query else "", filter, epoch = state.epoch)
        }
    }
    val needle = remember(home.query) { GroupingText.fold(home.query) }
    val searchLoading = online && searchUi.isSearching(home.query, filter)
    val activeSearchError = searchUi.errorFor(home.query, filter)
    val allHits = remember(searchUi, home.query) { searchUi.allHitsForQuery(home.query) }
    val activeSearchHits = remember(searchUi, home.query, filter) { searchUi.hitsForQuery(home.query, filter) }
    // The tab's badge counts everything that wants a look, whatever is being searched for.
    val macOnline = InboxRules.macActivityConfirmed(state)
    val attention = remember(state.threads, state.recentSessions, unread, online, macOnline, deliveryProblems) {
        SessionGroups(state, unread, "", online = online, macOnline = macOnline, deliveryProblems = deliveryProblems)
    }
    // Count actual rows (including local matches and resumed twins) before applying the selected pill.
    val allMatches = remember(attention, home.query, allHits, field) {
        if (needle.isEmpty()) attention else SessionGroups(state, unread, home.query, allHits, online = online, macOnline = macOnline, field = field, deliveryProblems = deliveryProblems)
    }
    val matches = remember(allMatches, activeSearchHits, filter, field) {
        if (filter == null && activeSearchHits == allHits) allMatches
        else SessionGroups(state, unread, home.query, activeSearchHits, filter, online = online, macOnline = macOnline, field = field, deliveryProblems = deliveryProblems)
    }
    val searchHitsByThread = matches.hitsByThread
    val searchHitsBySession = matches.hitsBySession
    val macActiveAll = matches.twins
    val projectsOpen = home.tab == 0 && view == SessionView.Projects
    val sections = remember(matches, view) { if (view == SessionView.Projects) emptyList() else matches.sections(view) }
    val allGroups = remember(attention, state.recentCwds) { attention.projects(state.recentCwds) }
    val matchingProjects = remember(allMatches, allGroups, projectsOpen) {
        if (projectsOpen && allMatches !== attention) allMatches.projects(state.recentCwds) else allGroups
    }
    val groups = remember(matches, matchingProjects, state.recentCwds, projectsOpen) {
        if (projectsOpen && matches !== allMatches) allMatches.projects(state.recentCwds, matches) else matchingProjects
    }
    val activeProjectsCount = remember(allGroups) {
        allGroups.count { it.status == AgentInboxStatus.NeedsYou || it.status == AgentInboxStatus.Working }
    }
    val hasWorkingProject = remember(allGroups) { allGroups.any { it.workingCount > 0 } }
    val matchedByProvider = remember(allMatches, matchingProjects, projectsOpen) {
        if (projectsOpen) return@remember ProjectGroupRules.providerCounts(matchingProjects)
        val live = allMatches.live
        val counts = HashMap<Provider?, Int>()
        for (rows in listOf(live.needsYou, live.working, live.doneUnread, live.idleLive)) {
            for (row in rows) counts[row.provider] = (counts[row.provider] ?: 0) + 1
        }
        for (row in allMatches.archived) {
            val kind = row.providerKind
            counts[kind] = (counts[kind] ?: 0) + 1
        }
        counts
    }
    val refused = studio.createAck?.takeUnless { it.ok }
    val readOnly = { Toast.makeText(context, R.string.read_only_hint, Toast.LENGTH_SHORT).show() }
    val openRecent: (RemoteRecentSession) -> Unit = { row ->
        if (allowWrite && online) studio.resumeSession(row) else studio.openSessionPreview(row)
    }
    val liveChatRow: @Composable (HarnessThreadSummary, ProjectGroup?, Modifier) -> Unit = { row, group, modifier ->
        val macTwin = group?.macActiveByThreadId?.get(row.threadId)
        val project = remember(row.cwd) { projectName(row.cwd) }
        ChatRow(row.provider, row.title, if (group == null) project else null, row.updatedAt, modifier,
            worktree = remember(row.cwd) { InboxRules.worktreeBadge(row.cwd) }, openIdle = online,
            status = if (group == null) AgentInboxStatus.Idle else InboxRules.statusOf(row, allMatches.visibleUnread, group.macActiveByThreadId.keys, online, deliveryProblems),
            reason = row.attention(deliveryProblems[row.threadId]), macTwin = macTwin, macLive = row.status == "idle" && macTwin != null,
            searchHit = searchHitsByThread[row.threadId], searchQuery = home.query,
            trailing = if (allowWrite) ({
                CloseAction(studio.closingThread == row.threadId, canWrite) { studio.requestClose(row, macTwin != null) }
            }) else null,
            onOpen = { studio.openAttention(row) })
    }

    Column(Modifier.fillMaxSize()) {
        Layout(modifier = Modifier.fillMaxWidth().padding(start = 20.dp, end = 14.dp, top = 10.dp, bottom = 8.dp), content = {
            ComputerMenu(studio, home = true)
            // Keep ConnectionDialog reachable even when the account needs a line of its own.
            ConnectionChip(state.connection, needsRepair, onConnection)
            state.cookOrder.minByOrNull { it.rank }?.let { first ->
                CookChip(first, home.tab == 2, quotasPrivacy) { home.tab = if (home.tab == 2) 0 else 2 }
            }
        }) { children, limits ->
            val gap = 8.dp.roundToPx()
            val width = limits.maxWidth
            val loose = limits.copy(minWidth = 0, minHeight = 0)
            val connection = children[1].measure(loose)
            val title = children[0].measure(loose.copy(maxWidth = (width - connection.width - gap).coerceAtLeast(0)))
            val account = children.getOrNull(2)?.measure(loose)
            val wrap = account != null && wrapHomeAccount(width, title.width, connection.width, account.width, gap)
            val accountHeight = account?.height ?: 0
            val rowHeight = maxOf(title.height, connection.height, if (wrap) 0 else accountHeight)
            layout(width, rowHeight + if (wrap) accountHeight else 0) {
                title.placeRelative(0, (rowHeight - title.height) / 2)
                connection.placeRelative(width - connection.width, (rowHeight - connection.height) / 2)
                if (account != null) {
                    if (wrap) account.placeRelative(width - account.width, rowHeight)
                    else account.placeRelative(width - connection.width - gap - account.width, (rowHeight - account.height) / 2)
                }
            }
        }
        // The pairing stays in place: scanning a new QR replaces it, backing out keeps retrying.
        if (needsRepair) RepairBanner(onScan = studio::openPairing)
        if (state.connection.status == "update_required") UpdateNotice(state.connection)
        if (problem != null) ProblemBanner(problem) { studio.dismissError(problem) }
        if (studio.opening) OpeningBar()

        Column(Modifier.padding(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            SegmentedTabs(home.tab, attention.live.needsYou.size + attention.live.working.size + attention.active.size + attention.live.doneUnread.size,
                urgent = attention.live.needsYou.isNotEmpty(),
                pendingNeedsYouCount = botsUi.pendingNeedsYouCount, activeBotRuns = if (online) botsUi.activeRunCount else 0,
                dark = dark, modifier = Modifier.padding(top = 4.dp)) { home.tab = it }
            if (home.tab == 0) {
                SearchField(home.query, field, studio::chooseSearchField, onSubmit = {
                    if (online) studio.updateSessionSearch(home.query, filter, immediate = true)
                }) { home.query = it }
                SessionViewTabs(view, chooseView, activeProjectsCount, attention.live.needsYou.isNotEmpty(), hasWorkingProject)
            } else {
                Spacer(Modifier.height(2.dp))
            }
        }
        if (home.tab == 0) {
            Row(Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 16.dp, vertical = 10.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                FilterPill(stringResource(R.string.filter_all), matchedByProvider.values.sum(), filter == null, null) { home.filter = null }
                for (provider in Provider.entries) {
                    FilterPill(provider.shortLabel(), matchedByProvider[provider] ?: 0, filter == provider, provider) {
                        home.filter = provider.name.takeUnless { filter == provider }
                    }
                }
            }
            if (activeSearchError != null) {
                SearchErrorStrip(activeSearchError, Modifier.padding(start = 16.dp, end = 16.dp, bottom = 8.dp)) {
                    studio.retrySessionSearch(home.query, filter)
                }
            }
        }
        HorizontalDivider()
        if (!allowWrite) ReadOnlyHint()

        Box(Modifier.weight(1f).fillMaxWidth()) {
            // Room under the last row for the + button.
            val listPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 2.dp, bottom = 96.dp)
            val emptySearch = needle.isNotEmpty() &&
                home.tab == 0 && (if (projectsOpen) groups.isEmpty() else matches.isEmpty)
            if (emptySearch) {
                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    if (searchLoading) SearchProgress()
                    else EmptySearch(home.query) {
                        home.query = ""
                        home.filter = null
                    }
                }
            } else when {
                home.tab == 0 && !projectsOpen -> LazyColumn(Modifier.fillMaxSize(), inboxList, listPadding) {
                    if (searchLoading) item(key = "searching") { SearchProgress(compact = true) }
                    if (matches.isEmpty) item(key = "empty") { EmptyHome(online) }
                    for ((status, entries) in sections) {
                        if (status != null) item(key = "header:$status") {
                            SectionHeader(sessionHeading(status), entries.size, status, dark)
                        }
                        items(entries, key = { it.key }) { entry ->
                            when (entry) {
                                is SessionEntry.Live -> {
                                    val row = entry.thread
                                    if (entry.status == AgentInboxStatus.Idle) liveChatRow(row, null, Modifier.animateItem())
                                    else AgentCard(
                                        row, entry.status, dark, Modifier.padding(bottom = 8.dp).animateItem(),
                                        macTwin = macActiveAll[row.threadId],
                                        searchHit = searchHitsByThread[row.threadId], searchQuery = home.query,
                                        reason = row.attention(deliveryProblems[row.threadId]), onOpen = { studio.openAttention(row) },
                                    )
                                }
                                is SessionEntry.Mac -> {
                                    val row = entry.session
                                    if (entry.status == AgentInboxStatus.Working) MacWorkingSessionCard(
                                        row, enabled = !allowWrite || !studio.commandPending,
                                        modifier = Modifier.padding(bottom = 8.dp).animateItem(),
                                        searchHit = searchHitsBySession[row.rowKey], searchQuery = home.query,
                                    ) { openRecent(row) }
                                    else RecentChatRow(
                                        row, studio, refused, allowWrite, Modifier.animateItem(), online = macOnline,
                                        searchHit = searchHitsBySession[row.rowKey], searchQuery = home.query,
                                    ) { openRecent(row) }
                                }
                            }
                        }
                    }
                }
                projectsOpen -> LazyColumn(Modifier.fillMaxSize(), projectList, listPadding) {
                    if (searchLoading) item(key = "searching") { SearchProgress(compact = true) }
                    if (groups.isEmpty()) item(key = "empty") { EmptyHome(online) }
                    for (group in groups) {
                        // A search lists its matches without a tap on every project.
                        val expanded = group.key in home.expanded || needle.isNotEmpty()
                        item(key = "project:" + group.key) {
                            ProjectCard(group, expanded, canWrite, Modifier.padding(top = 8.dp).animateItem(), online = online,
                                onToggle = { home.expanded = if (group.key in home.expanded) home.expanded - group.key else home.expanded + group.key },
                                onNew = { if (canWrite) onNewChat(group.cwd) else if (!allowWrite) readOnly() })
                        }
                        if (!expanded) continue
                        items(group.liveThreads, key = { "live:" + it.threadId }) { row ->
                            liveChatRow(row, group, Modifier.padding(start = 12.dp).animateItem())
                        }
                        items(group.recentSessions, key = { "recent:" + it.rowKey }) { row ->
                            RecentChatRow(
                                row, studio, refused, allowWrite, Modifier.padding(start = 12.dp).animateItem(),
                                online = macOnline, showProject = false, searchHit = searchHitsBySession[row.rowKey], searchQuery = home.query,
                            ) { openRecent(row) }
                        }
                    }
                }
                home.tab == 2 -> QuotasScreen(
                    ui = quotasState.value,
                    online = online,
                    canWrite = online && allowWrite,
                    onCheckFreshness = studio::onQuotasTabVisible,
                    listState = quotasList,
                    onRefreshAll = studio::refreshAllQuotas,
                    onRefreshAccount = studio::refreshAccountQuota,
                    onStart5h = studio::start5hTimer,
                    onActivateAccount = studio::activateRemoteAccount,
                    onChangeRange = studio::changeQuotasRange,
                    onTogglePrivacy = studio::toggleQuotasPrivacy,
                    onToggleMacNotifications = studio::toggleMacNotifications,
                    onUpdateMobileAlertPrefs = { done, reset, keepAlive -> studio.updateMobileAlertPrefs(done, reset, keepAlive) },
                    onUpdateBankedResetReminder = { enabled, minutes -> studio.updateBankedResetReminder(enabled, minutes) },
                    onResetBankedReminderMinutes = studio::resetBankedReminderMinutesToDefault,
                    onSendTestBankedResetReminder = studio::sendTestBankedResetReminder,
                    onToggleBankedReminderMinute = studio::toggleBankedReminderMinute,
                    onAddBankedReminderMinute = studio::addBankedReminderMinute,
                    onRequestNotificationPermission = studio::requestNotificationPermission,
                    linkVersion = studio.linkVersion,
                    modifier = Modifier.fillMaxSize(),
                )
                else -> BotsScreen(
                    studio = studio,
                    state = state,
                    session = session,
                    privacy = quotasPrivacy,
                    controller = botsController,
                    listState = botsList,
                    modifier = Modifier.fillMaxSize(),
                )
            }
            if (home.tab == 0) {
                FloatingActionButton(onClick = { if (canWrite) onNewChat(null) else if (!allowWrite) readOnly() },
                    modifier = Modifier.align(Alignment.BottomEnd).navigationBarsPadding().padding(16.dp).alpha(if (canWrite) 1f else .45f),
                    shape = RoundedCornerShape(16.dp), containerColor = colors.primary, contentColor = colors.onPrimary) {
                    Icon(Icons.Default.Add, stringResource(R.string.new_chat))
                }
            }
        }
    }

    confirmClose?.let { pending ->
        val row = InboxRules.closeRow(state.threads, pending)
        if (row == null) studio.cancelClose() else AlertDialog(onDismissRequest = studio::cancelClose,
            title = { Text(stringResource(R.string.close_chat)) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(displayTitle(row.title), maxLines = 2, overflow = TextOverflow.Ellipsis)
                    Text(stringResource(R.string.close_chat_warning))
                }
            },
            confirmButton = {
                TextButton(enabled = canWrite, onClick = { studio.confirmClose(pending, canWrite) },
                    colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error)) {
                    Text(stringResource(R.string.close_chat))
                }
            },
            dismissButton = { TextButton(onClick = studio::cancelClose) { Text(stringResource(R.string.cancel)) } })
    }
}

internal fun wrapHomeAccount(width: Int, title: Int, connection: Int, account: Int, gap: Int) =
    title + account + connection + 2 * gap > width

/** The account to burn first. A tap jumps directly to the Quotas tab. */
@Composable
private fun CookChip(first: CookOrderProjection, open: Boolean, privacy: Boolean = false, onToggle: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val dark = isSystemInDarkTheme()
    val brand = quotaBrandColor(first.provider)
    val ink = quotaBrandInk(first.provider, dark)
    val pctText = first.weeklyRemaining?.takeIf { it.isFinite() }?.let { "· ${pct(it)}" }.orEmpty()
    val shortIdentity = remember(first.label, first.provider, privacy) {
        quotaChipIdentity(first.provider, first.label, privacy = privacy)
    }
    Surface(
        onClick = onToggle,
        shape = CircleShape,
        color = if (open) brand.copy(alpha = 0.16f) else colors.surfaceContainerLow,
        border = BorderStroke(1.dp, if (open) brand.copy(alpha = 0.55f) else colors.outlineVariant),
    ) {
        Row(
            Modifier.heightIn(min = 30.dp).padding(horizontal = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Text("🔥 #${first.rank}", style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.Bold, maxLines = 1)
            QuotaEmblem(first.provider, size = 13.dp)
            Text(
                shortIdentity, Modifier.weight(1f, fill = false),
                style = MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum"),
                fontWeight = FontWeight.SemiBold,
                color = ink,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (pctText.isNotEmpty()) Text(pctText, style = MaterialTheme.typography.labelSmall, color = ink, maxLines = 1)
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

@StringRes
private fun sessionHeading(status: AgentInboxStatus) =
    if (status == AgentInboxStatus.NeedsYou) R.string.session_view_needs_you else statusBadgeRes(status)

@Composable
private fun SessionViewTabs(
    selected: SessionView, onSelect: (SessionView) -> Unit,
    activeProjects: Int = 0, urgent: Boolean = false, working: Boolean = false,
) {
    val colors = MaterialTheme.colorScheme
    Row(Modifier.fillMaxWidth().selectableGroup()) {
        for (view in SessionView.entries) {
            val chosen = view == selected
            val label = when (view) {
                SessionView.Projects -> R.string.session_view_projects
                SessionView.Status -> R.string.session_view_status
                SessionView.Recent -> R.string.session_view_recent
            }
            Row(
                Modifier.weight(1f).heightIn(min = 40.dp)
                    .selectable(chosen, role = Role.Tab) { onSelect(view) }
                    .drawBehind {
                        val line = (if (chosen) 2.dp else 1.dp).toPx()
                        drawRect(if (chosen) colors.onSurface else colors.outlineVariant,
                            topLeft = Offset(0f, size.height - line), size = Size(size.width, line))
                    }.padding(horizontal = 2.dp, vertical = 6.dp),
                horizontalArrangement = Arrangement.spacedBy(4.dp, Alignment.CenterHorizontally),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(stringResource(label), Modifier.weight(1f, fill = false), maxLines = 1, overflow = TextOverflow.Ellipsis,
                    style = MaterialTheme.typography.labelLarge, color = if (chosen) colors.onSurface else colors.onSurfaceVariant,
                    fontWeight = if (chosen) FontWeight.Bold else FontWeight.Medium)
                if (view == SessionView.Projects && activeProjects > 0) {
                    StatusPill(activeProjects.toString(), if (urgent) AgentInboxStatus.NeedsYou else AgentInboxStatus.Working,
                        isSystemInDarkTheme(), pulse = working)
                }
            }
        }
    }
}

@Composable
private fun SegmentedTabs(
    selected: Int, attention: Int, urgent: Boolean,
    pendingNeedsYouCount: Int = 0, activeBotRuns: Int = 0, dark: Boolean,
    modifier: Modifier = Modifier, onSelect: (Int) -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    Surface(modifier.fillMaxWidth(), shape = RoundedCornerShape(11.dp), color = if (dark) colors.surfaceContainerLow else colors.surfaceVariant) {
        Layout(modifier = Modifier.padding(3.dp), content = {
            for ((index, label) in listOf(0 to R.string.sessions, 2 to R.string.tab_quotas, 3 to R.string.tab_bots)) {
                val chosen = index == selected
                Surface(selected = chosen, onClick = { onSelect(index) }, shape = RoundedCornerShape(8.dp),
                    color = if (!chosen) Color.Transparent else if (dark) colors.surfaceContainerHigh else colors.surface,
                    contentColor = if (chosen) colors.onSurface else colors.onSurfaceVariant,
                    border = if (chosen) BorderStroke(1.dp, colors.outlineVariant) else null) {
                    Row(Modifier.height(34.dp).padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp, Alignment.CenterHorizontally)) {
                        Text(stringResource(label), modifier = Modifier.weight(1f, fill = false), style = MaterialTheme.typography.labelMedium,
                            fontWeight = if (chosen) FontWeight.SemiBold else FontWeight.Medium,
                            maxLines = 1, overflow = TextOverflow.Ellipsis)
                        if (index == 0 && attention > 0) {
                            val tone = if (urgent) amber() else colors.onSurfaceVariant
                            Surface(shape = CircleShape, color = tone.copy(alpha = .16f), contentColor = tone) {
                                Text(attention.toString(), Modifier.padding(horizontal = 6.dp, vertical = 1.dp),
                                    style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold)
                            }
                        }
                        if (index == 3 && pendingNeedsYouCount > 0) {
                            val tone = amber()
                            Surface(shape = CircleShape, color = tone.copy(alpha = .18f), contentColor = tone) {
                                Text(pendingNeedsYouCount.toString(), Modifier.padding(horizontal = 6.dp, vertical = 1.dp),
                                    style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold)
                            }
                        } else if (index == 3 && activeBotRuns > 0) {
                            StatusPill(activeBotRuns.toString(), AgentInboxStatus.Working, dark, pulse = true)
                        }
                    }
                }
            }
        }) { tabs, limits ->
            val gap = 4.dp.roundToPx()
            val widths = TabWidthRules.widths(tabs.map { it.maxIntrinsicWidth(Constraints.Infinity) },
                limits.maxWidth - gap * (tabs.size - 1), slack = 8.dp.roundToPx())
            val placed = tabs.mapIndexed { i, tab -> tab.measure(Constraints.fixedWidth(widths[i])) }
            layout(limits.maxWidth, placed.maxOf { it.height }) {
                var x = 0
                for (tab in placed) { tab.placeRelative(x, 0); x += tab.width + gap }
            }
        }
    }
}

// Include the frame before LaunchedEffect starts the new request, so "no results" never flashes.
private fun SessionSearchUiState.isSearching(rawQuery: String, filter: Provider? = null): Boolean =
    SearchQueryRules.isDeepSearchable(rawQuery) && (query != SearchQueryRules.normalized(rawQuery) ||
        (filter != null && scopedProvider != filter) || isLoadingFor(rawQuery, filter))

@Composable
private fun SearchField(query: String, field: SearchFieldScope, choose: (SearchFieldScope) -> Unit, onSubmit: () -> Unit = {}, onChange: (String) -> Unit) {
    val colors = MaterialTheme.colorScheme
    val keyboard = LocalSoftwareKeyboardController.current
    val focusManager = LocalFocusManager.current
    Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(10.dp), color = Color.Transparent,
        border = BorderStroke(1.dp, colors.outlineVariant)) {
        Row(Modifier.heightIn(min = 48.dp).padding(end = 4.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            var expanded by remember { mutableStateOf(false) }
            Box {
                Row(Modifier.clickable(role = Role.Button, onClickLabel = stringResource(R.string.search_scope)) { expanded = true }
                    .heightIn(min = 48.dp).padding(horizontal = 10.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(stringResource(field.label), style = MaterialTheme.typography.labelLarge, color = colors.onSurface)
                    Icon(Icons.Default.ExpandMore, null, Modifier.size(18.dp), tint = colors.onSurfaceVariant)
                }
                DropdownMenu(expanded = expanded, onDismissRequest = { expanded = false }) {
                    SearchFieldScope.entries.forEach { option ->
                        DropdownMenuItem(text = { Text(stringResource(option.label)) }, onClick = {
                            expanded = false
                            choose(option)
                        }, trailingIcon = {
                            if (field == option) Icon(Icons.Default.Check, null, Modifier.size(18.dp))
                        })
                    }
                }
            }
            Box(Modifier.width(1.dp).height(18.dp).background(colors.outlineVariant))
            Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
                if (query.isEmpty()) Text(stringResource(R.string.search_chats), style = MaterialTheme.typography.bodyMedium,
                    color = colors.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
                BasicTextField(query, onChange, Modifier.fillMaxWidth(), singleLine = true,
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                    keyboardActions = KeyboardActions(onSearch = {
                        focusManager.clearFocus()
                        keyboard?.hide()
                        onSubmit()
                    }),
                    textStyle = MaterialTheme.typography.bodyMedium.copy(color = colors.onSurface), cursorBrush = SolidColor(colors.onSurface))
            }
            if (query.isNotEmpty()) IconButton(onClick = { onChange("") }, Modifier.size(44.dp)) {
                Icon(Icons.Default.Close, stringResource(R.string.search_clear), Modifier.size(16.dp), tint = colors.onSurfaceVariant)
            }
        }
    }
}

@Composable
private fun SearchErrorStrip(error: String, modifier: Modifier = Modifier, onRetry: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    Surface(modifier.fillMaxWidth(), shape = RoundedCornerShape(10.dp),
        color = colors.errorContainer, contentColor = colors.onErrorContainer) {
        Row(Modifier.padding(start = 12.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(errorText(error), Modifier.weight(1f).padding(vertical = 6.dp), style = MaterialTheme.typography.bodySmall)
            TextButton(onClick = onRetry) {
                Text(stringResource(R.string.search_retry), color = colors.onErrorContainer)
            }
        }
    }
}

@Composable
private fun SearchProgress(compact: Boolean = false) {
    Row(Modifier.fillMaxWidth().padding(vertical = 8.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp, if (compact) Alignment.Start else Alignment.CenterHorizontally),
        verticalAlignment = Alignment.CenterVertically) {
        CircularProgressIndicator(Modifier.size(if (compact) 14.dp else 22.dp), strokeWidth = 2.dp,
            color = LocalInstrumentTokens.current.signalOrange)
        Text(stringResource(R.string.search_searching_mac), color = MaterialTheme.colorScheme.onSurfaceVariant,
            style = if (compact) MaterialTheme.typography.bodySmall else MaterialTheme.typography.bodyMedium)
    }
}

@Composable
private fun EmptySearch(query: String, onClear: () -> Unit) {
    Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(horizontal = 24.dp, vertical = 12.dp),
        horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(stringResource(R.string.search_no_results_title, query.trim()), style = MaterialTheme.typography.titleMedium,
            textAlign = TextAlign.Center, maxLines = 2, overflow = TextOverflow.Ellipsis)
        Text(stringResource(R.string.search_no_results_body), style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center)
        TextButton(onClick = onClear) { Text(stringResource(R.string.search_clear)) }
    }
}

/** Highlighted prompt/message match context shown under matched Inbox & Projects rows. */
@Composable
private fun SearchMatchExcerpt(hit: RemoteSessionSearchHit, query: String) {
    if (hit.matchRole == "title" || hit.matchRole == "project") return
    val snippet = hit.matchSnippet.trim()
    if (snippet.isEmpty()) return
    val tokens = LocalInstrumentTokens.current
    val isUser = hit.matchRole == "user"
    val roleLabel = when (hit.matchRole) {
        "user" -> stringResource(R.string.search_match_prompt)
        "assistant" -> stringResource(R.string.search_match_reply)
        "title" -> stringResource(R.string.search_match_title)
        else -> stringResource(R.string.search_match_project)
    }
    val highlightColor = if (tokens.dark) Color(0xFFFF8A4C) else Color(0xFFC2410C)
    val badgeBg = if (isUser) tokens.signalOrange.copy(alpha = if (tokens.dark) 0.22f else 0.14f)
        else tokens.well
    val badgeInk = if (isUser) highlightColor else tokens.mutedInk
    val normalized = remember(snippet) { GroupingText.nfc(snippet) }
    val ranges = remember(normalized, query) { SearchHighlightRules.ranges(normalized, query) }
    val annotated = remember(normalized, ranges, highlightColor) {
        buildAnnotatedString {
            var cursor = 0
            for (r in ranges) {
                val s = r.first.coerceIn(cursor, normalized.length)
                val e = (r.last + 1).coerceIn(s, normalized.length)
                if (s > cursor) append(normalized.substring(cursor, s))
                if (e > s) {
                    withStyle(SpanStyle(color = highlightColor, fontWeight = FontWeight.Bold)) {
                        append(normalized.substring(s, e))
                    }
                }
                cursor = e
            }
            if (cursor < normalized.length) append(normalized.substring(cursor))
        }
    }
    Surface(
        modifier = Modifier.fillMaxWidth().padding(top = 2.dp),
        shape = RoundedCornerShape(6.dp),
        color = tokens.well.copy(alpha = if (tokens.dark) 0.65f else 0.72f),
        border = BorderStroke(1.dp, if (isUser) tokens.signalOrange.copy(alpha = 0.28f) else tokens.border),
    ) {
        Row(
            Modifier.padding(horizontal = 7.dp, vertical = 4.dp),
            verticalAlignment = Alignment.Top,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Surface(shape = RoundedCornerShape(4.dp), color = badgeBg) {
                Text(
                    if (hit.matchCount > 1) "$roleLabel · ${hit.matchCount}" else roleLabel,
                    Modifier.padding(horizontal = 5.dp, vertical = 1.dp),
                    style = MaterialTheme.typography.labelSmall.telemetry(),
                    fontWeight = FontWeight.Bold,
                    color = badgeInk,
                    maxLines = 1,
                )
            }
            Text(
                annotated,
                Modifier.weight(1f),
                style = MaterialTheme.typography.bodySmall,
                color = tokens.ink.copy(alpha = 0.9f),
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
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
    thread: HarnessThreadSummary, status: AgentInboxStatus, dark: Boolean, modifier: Modifier = Modifier,
    macTwin: RemoteRecentSession?, searchHit: RemoteSessionSearchHit? = null, searchQuery: String = "",
    reason: AttentionReason?, onOpen: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val tone = StatusColors.of(status)
    val urgent = status == AgentInboxStatus.NeedsYou
    val macLive = status == AgentInboxStatus.Working && thread.status == "idle" && macTwin != null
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
                        macLive -> stringResource(R.string.status_working_mac)
                        urgent && reason != null -> reason.label() + if (pending > 1uL) " " + pending else ""
                        status == AgentInboxStatus.Working && thread.status != "idle" -> threadStatusLabel(thread.status) ?: statusBadgeLabel(status)
                        else -> statusBadgeLabel(status)
                    }, style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold, color = StatusColors.ink(status, dark), maxLines = 1)
                    val meta = listOfNotNull(remember(thread.cwd) { projectName(thread.cwd) }, relativeTime(thread.updatedAt))
                        .joinToString(" · ")
                    if (meta.isNotEmpty()) Text("· $meta", Modifier.weight(1f, fill = false), style = MaterialTheme.typography.labelSmall,
                        color = colors.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                if (macLive && !macTwin?.liveActivity.isNullOrBlank()) {
                    Text(macTwin?.liveActivity.orEmpty(), style = MaterialTheme.typography.labelSmall, color = StatusColors.ink(status, dark),
                        maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                remember(thread.cwd) { InboxRules.worktreeBadge(thread.cwd) }?.let { WorktreeBadge(it) }
                if (searchHit != null) SearchMatchExcerpt(searchHit, searchQuery)
            }
            // One tap opens the chat with its approval sheet already up.
            if (reason == AttentionReason.Approval) Button(onClick = onOpen, shape = RoundedCornerShape(10.dp), modifier = Modifier.heightIn(min = 36.dp),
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

@Composable
private fun MacWorkingSessionCard(
    row: RemoteRecentSession, enabled: Boolean, modifier: Modifier = Modifier,
    searchHit: RemoteSessionSearchHit? = null, searchQuery: String = "", onOpen: () -> Unit,
) {
    ChatRow(row.providerKind, row.title, DrawerRules.projectLabel(row), row.updatedAt, modifier,
        status = AgentInboxStatus.Working, macLive = true, liveStep = row.liveActivity,
        searchHit = searchHit, searchQuery = searchQuery,
        enabled = row.providerKind != null && enabled, onOpen = onOpen)
}

/** A chat in the inbox or an expanded project, including sessions running on the Mac. */
@Composable
private fun ChatRow(
    provider: Provider?, title: String, project: String?, time: String?, modifier: Modifier = Modifier, snippet: String? = null,
    desktopOnly: Boolean = false, worktree: String? = null, status: AgentInboxStatus = AgentInboxStatus.Idle,
    reason: AttentionReason? = null, macTwin: RemoteRecentSession? = null, macLive: Boolean = false, liveStep: String? = macTwin?.liveActivity,
    openIdle: Boolean = false, archivedIdle: Boolean = false, enabled: Boolean = true,
    opening: Boolean = false, problem: String? = null, searchHit: RemoteSessionSearchHit? = null, searchQuery: String = "",
    trailing: (@Composable () -> Unit)? = null, onOpen: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val muted = colors.onSurfaceVariant
    val active = status == AgentInboxStatus.Working || status == AgentInboxStatus.NeedsYou
    val tone = StatusColors.of(status)
    val ink = StatusColors.ink(status, isSystemInDarkTheme())
    Surface(onClick = onOpen, enabled = enabled, modifier = modifier.fillMaxWidth(), shape = RoundedCornerShape(10.dp),
        color = if (active) colors.surfaceContainerLow else Color.Transparent,
        border = if (active) BorderStroke(1.dp, tone.copy(alpha = .38f)) else null) {
        Row(Modifier.drawBehind {
            if (active) drawRect(tone, size = Size(3.dp.toPx(), size.height))
        }.padding(start = if (active) 12.dp else 6.dp, end = if (trailing == null) 6.dp else 0.dp, top = 9.dp, bottom = 9.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            if (provider != null) ProviderEmblem(provider, size = 22.dp) else Spacer(Modifier.size(22.dp))
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(displayTitle(title), Modifier.weight(1f, fill = false), style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Medium, maxLines = 1, overflow = TextOverflow.Ellipsis,
                        color = colors.onSurface.copy(alpha = if (enabled || opening) 1f else .5f))
                    // The desktop app's own chat opens as a read-only transcript.
                    if (desktopOnly) Pill(stringResource(R.string.desktop_only_badge), muted)
                }
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                    if (status != AgentInboxStatus.Idle) {
                        PulseDot(tone, active = status == AgentInboxStatus.Working)
                        Text(reason?.label() ?: if (macLive && status == AgentInboxStatus.Working) stringResource(R.string.status_working_mac) else statusBadgeLabel(status),
                            style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.Bold, color = ink, maxLines = 1)
                    } else if (openIdle) {
                        Text(stringResource(R.string.status_open_idle), style = MaterialTheme.typography.labelSmall,
                            fontWeight = FontWeight.SemiBold, color = muted, maxLines = 1)
                    }
                    val hasLeadLabel = status != AgentInboxStatus.Idle || openIdle
                    val meta = listOfNotNull(project, if (archivedIdle) stringResource(R.string.status_archived_idle) else null,
                        relativeTime(time)).joinToString(" · ")
                    if (meta.isNotEmpty()) Text((if (hasLeadLabel) "· " else "") + meta, Modifier.weight(1f, fill = false),
                        style = MaterialTheme.typography.labelSmall, color = muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    if (worktree != null) WorktreeBadge(worktree)
                }
                if (active && !liveStep.isNullOrBlank()) {
                    Text(liveStep, style = MaterialTheme.typography.bodySmall, fontWeight = FontWeight.SemiBold,
                        color = ink, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                when {
                    opening -> {
                        Text(stringResource(R.string.opening_chat), style = MaterialTheme.typography.labelSmall, color = muted)
                        LinearProgressIndicator(Modifier.fillMaxWidth().padding(top = 2.dp))
                    }
                    problem != null -> Text(errorText(problem), style = MaterialTheme.typography.labelSmall, color = colors.error)
                    searchHit != null && searchHit.matchSnippet.isNotBlank() -> SearchMatchExcerpt(searchHit, searchQuery)
                    snippet != null && searchQuery.isBlank() -> Text(snippet, style = MaterialTheme.typography.bodySmall, maxLines = 1,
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
    online: Boolean = true, showProject: Boolean = true, searchHit: RemoteSessionSearchHit? = null, searchQuery: String = "", onOpen: () -> Unit,
) {
    val target = studio.resumeTarget == row.rowKey
    // A transcript opens without a command, so only a resume waits for the one in flight.
    ChatRow(row.providerKind, row.title, DrawerRules.projectLabel(row).takeIf { showProject }, row.updatedAt, modifier,
        snippet = remember(row.preview) { row.preview?.lineSequence()?.firstOrNull { it.isNotBlank() }?.trim() },
        desktopOnly = !row.cliResumable, worktree = remember(row.cwd) { InboxRules.worktreeBadge(row.cwd) },
        status = if (online && row.isActive) AgentInboxStatus.Working else AgentInboxStatus.Idle,
        macLive = online && row.isActive, liveStep = row.liveActivity.takeIf { online }, archivedIdle = online && !row.isActive,
        enabled = row.providerKind != null && (!allowWrite || !row.cliResumable || !studio.commandPending), opening = target && studio.opening,
        problem = refused?.takeIf { target }?.let { it.error ?: stringResource(R.string.command_declined) },
        searchHit = searchHit, searchQuery = searchQuery, onOpen = onOpen)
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

@Composable
private fun StatusPill(label: String, status: AgentInboxStatus, dark: Boolean, pulse: Boolean = status == AgentInboxStatus.Working) {
    val tone = StatusColors.of(status)
    Surface(shape = CircleShape, color = tone.copy(alpha = .14f), contentColor = StatusColors.ink(status, dark)) {
        Row(Modifier.padding(horizontal = 6.dp, vertical = 2.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp)) {
            PulseDot(tone, active = pulse)
            Text(label, style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.Bold, maxLines = 1)
        }
    }
}

/** A project and its rolled-up state. A tap lists its chats from every provider; + starts one in its folder. */
@Composable
private fun ProjectCard(
    group: ProjectGroup, expanded: Boolean, canWrite: Boolean, modifier: Modifier = Modifier, online: Boolean, onToggle: () -> Unit, onNew: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val muted = colors.onSurfaceVariant
    val dark = isSystemInDarkTheme()
    val active = group.status == AgentInboxStatus.NeedsYou || group.status == AgentInboxStatus.Working
    val tone = StatusColors.of(group.status)
    Surface(onClick = onToggle, modifier = modifier.fillMaxWidth(), shape = RoundedCornerShape(14.dp), color = colors.surface,
        border = BorderStroke(1.dp, if (active) tone.copy(alpha = .45f) else colors.outlineVariant)) {
        Row(Modifier.drawBehind {
            if (active) drawRect(tone, size = Size(3.5.dp.toPx(), size.height))
        }.padding(start = 14.dp, end = 10.dp, top = 8.dp, bottom = 8.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Icon(Icons.Outlined.Folder, null, Modifier.size(20.dp), tint = muted)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(group.name.ifEmpty { stringResource(R.string.project_other) }, Modifier.weight(1f, fill = false),
                        style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    if (group.status != AgentInboxStatus.Idle) {
                        val label = when (group.status) {
                            AgentInboxStatus.NeedsYou -> stringResource(R.string.status_needs_you_count, group.needsYouCount.coerceAtLeast(1))
                            AgentInboxStatus.Working -> stringResource(R.string.status_working_count, group.workingCount.coerceAtLeast(1))
                            else -> statusBadgeLabel(group.status)
                        }
                        StatusPill(label, group.status, dark)
                    }
                }
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                    for (provider in Provider.entries) if (provider in group.providers) BrandDot(provider)
                    val chatCount = group.liveThreads.size + group.recentSessions.size
                    Text(pluralStringResource(R.plurals.project_chats_count, chatCount, chatCount),
                        style = MaterialTheme.typography.labelSmall, color = muted, maxLines = 1)
                    if (online && group.status == AgentInboxStatus.Idle) Text("· " + stringResource(R.string.status_idle),
                        style = MaterialTheme.typography.labelSmall, color = muted, maxLines = 1)
                }
                if (!expanded && !group.activeHeadline.isNullOrBlank()) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                        group.activeProvider?.let { ProviderEmblem(it, size = 14.dp, dark = dark) }
                        Text(group.activeHeadline, style = MaterialTheme.typography.labelSmall, color = StatusColors.ink(group.status, dark),
                            maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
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
private fun ProblemBanner(problem: String, onFork: (() -> Unit)? = null, canFork: Boolean = false, onDismiss: () -> Unit) {
    Surface(Modifier.fillMaxWidth(), color = MaterialTheme.colorScheme.errorContainer, contentColor = MaterialTheme.colorScheme.onErrorContainer) {
        Row(Modifier.padding(start = 16.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(errorText(problem), Modifier.weight(1f).padding(vertical = 6.dp), style = MaterialTheme.typography.bodySmall)
            if (onFork != null) TextButton(onClick = onFork, enabled = canFork) { Text(stringResource(R.string.codex_fork)) }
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

/**
 * Preview a Mac session while its transcript and runtime state refresh. [relayNotice] sits right above
 * the input area, where a live chat keeps it, so previews and live threads share one layout.
 */
@Composable
private fun ColumnScope.SessionPreview(
    source: RemoteRecentSession, provider: Provider, transcript: RemoteSessionTranscript?, error: String?, skin: ProviderChatSkin,
    allowWrite: Boolean, canWrite: Boolean, live: Boolean,
    privateMode: Boolean, activeWriterOnMac: Boolean, queueDraft: Draft, queueNotice: String?, queueError: String?,
    onRetry: () -> Unit, onResumeInCli: (RemoteRecentSession) -> Unit,
    onQueuePrompt: (String) -> Unit,
    onFork: () -> Unit,
    loadAttachment: AttachmentLoader = AttachmentLoader.None,
    relayNotice: @Composable () -> Unit,
) {
    val cliResumable = source.resumeId.isNotBlank() && (transcript?.cliResumable ?: source.cliResumable)
    val previewWorking = resolveMacLiveness(source, transcript)
    val isCodexActiveWriter = provider == Provider.Codex && activeWriterOnMac
    val queueing = queueDraft.queueing
    if (isCodexActiveWriter) {
        Notice(stringResource(if (allowWrite) R.string.codex_active_writer_banner else R.string.codex_writer_locked), skin.accentInk)
    } else if (!previewWorking && !cliResumable) {
        Notice(stringResource(R.string.desktop_only_banner), skin.accentInk)
    }

    val snapshot = remember(source, transcript, provider, previewWorking) {
        if (transcript == null && !previewWorking) null else {
            val items = transcript?.items.orEmpty().distinctBy { it.id }
            val activeTurn = if (previewWorking) items.lastOrNull()?.turnId else null
            val thread = HarnessThreadSummary(threadId = "preview:" + source.rowKey, provider = provider,
                title = transcript?.title ?: source.title, cwd = transcript?.cwd ?: source.cwd, status = "idle",
                activeTurnId = activeTurn, settings = provider.defaultSettings(), epoch = "preview", lastSeq = 0uL,
                updatedAt = (transcript?.updatedAt ?: source.updatedAt).orEmpty())
            ThreadSnapshot(thread, items = items, latestPlan = transcript?.latestPlan.orEmpty(), epoch = "preview", seq = 0uL)
        }
    }
    if (error != null) {
        Row(Modifier.fillMaxWidth().padding(start = 12.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(errorText(error), Modifier.weight(1f), color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall)
            IconButton(onClick = onRetry) { Icon(Icons.Default.Refresh, stringResource(R.string.reconnect), tint = skin.accentInk) }
        }
    }
    when {
        snapshot != null || (transcript == null && error == null) -> {
            ChatCanvas(snapshot, skin, Modifier.weight(1f), externalWorking = previewWorking, nativePreview = true, archiveId = transcript?.id, privateMode = privateMode,
                live = live, loadAttachment = loadAttachment)
        }
        else -> Column(Modifier.weight(1f).fillMaxWidth().padding(24.dp), horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp, Alignment.CenterVertically)) {
            ProviderEmblem(provider, size = 44.dp, dark = skin.dark)
        }
    }
    relayNotice()
    if (isCodexActiveWriter && queueDraft.unconfirmedQueue != null) {
        if (queueError != null) Text(queueError, Modifier.padding(horizontal = 20.dp),
            color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall)
        QueueReview(queueDraft, queueDraft, canWrite, onQueuePrompt)
    } else if (isCodexActiveWriter) {
        if (allowWrite) {
            queueNotice?.let { Notice(it, skin.accentInk) }
            Button(onClick = onFork, enabled = canWrite && queueDraft.canFork, shape = skin.buttonShape,
                modifier = Modifier.align(Alignment.CenterHorizontally).padding(horizontal = 12.dp, vertical = 8.dp)
                    .widthIn(max = 420.dp).fillMaxWidth().heightIn(min = 52.dp)) {
                Text(stringResource(R.string.codex_fork), style = MaterialTheme.typography.titleSmall)
            }
        } else Notice(stringResource(R.string.read_only_hint), amber())
    } else if (cliResumable || !allowWrite) {
        Column(Modifier.fillMaxWidth().padding(start = 12.dp, end = 12.dp, top = 6.dp, bottom = 10.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp), horizontalAlignment = Alignment.CenterHorizontally) {
            if (!allowWrite) Text(stringResource(R.string.read_only_hint), color = amber(), style = MaterialTheme.typography.bodySmall)
            if (cliResumable) {
                Button(onClick = { onResumeInCli(source.copy(cliResumable = cliResumable)) }, enabled = canWrite && !queueing, shape = skin.buttonShape,
                    modifier = Modifier.widthIn(max = 420.dp).fillMaxWidth().heightIn(min = 52.dp)) {
                    Icon(Icons.AutoMirrored.Filled.ArrowForward, null, Modifier.size(18.dp))
                    Spacer(Modifier.width(8.dp))
                    Text(stringResource(R.string.resume), style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
        }
    }
}

@Composable
private fun QueueReview(source: Draft, target: Draft, enabled: Boolean = true, retry: ((String) -> Unit)? = null) {
    val attempt = source.unconfirmedQueue ?: return
    val korean = LocalConfiguration.current.locales[0].language == "ko"
    var review by remember(attempt.commandId) { mutableStateOf(false) }
    TextButton(onClick = { review = true }) {
        Text(if (korean) "메시지 전송 여부 확인" else "Review unconfirmed message")
    }
    if (!review) return
    AlertDialog(onDismissRequest = { review = false },
        title = { Text(if (korean) "대화에 이 메시지가 보이나요?" else "Is this message in the chat?") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Text(if (korean) "Mac에 이미 전달됐을 수 있어요. 다시 보내면 같은 메시지가 두 번 전송될 수 있어요."
                    else "Your Mac may have received it. Sending again could duplicate the message.")
                Text(attempt.prompt)
            }
        },
        confirmButton = {
            TextButton(enabled = enabled, onClick = {
                review = false
                if (retry == null) source.reviewQueue(attempt, target, restore = true)
                else if (source.unconfirmedQueue == attempt) retry(attempt.prompt)
            }) {
                if (retry != null) Text(if (korean) "다시 보내기" else "Send again")
                else Text(if (korean) "입력창에 추가" else "Add to draft")
            }
        },
        dismissButton = {
            if (retry != null) TextButton(onClick = { source.reviewQueue(attempt, target, restore = true) }) {
                Text(if (korean) "초안 편집" else "Edit draft")
            }
            TextButton(onClick = { source.reviewQueue(attempt, target, restore = false) }) {
                Text(if (korean) "대화에서 확인했어요" else "Already sent")
            }
        })
}

@Composable
private fun Notice(text: String, color: Color) {
    Surface(Modifier.fillMaxWidth(), color = color.copy(alpha = .16f), contentColor = color) {
        Text(text, Modifier.padding(horizontal = 12.dp, vertical = 10.dp), style = MaterialTheme.typography.bodySmall)
    }
}

@Composable
private fun runtimeClock(connection: ConnectionStatus, studio: NocapViewModel): State<Long> {
    val lifecycleOwner = LocalLifecycleOwner.current
    return produceState(System.currentTimeMillis(), connection, studio, lifecycleOwner) {
        lifecycleOwner.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (true) {
                if (connection.status == "connected") studio.refreshSyncTime()
                value = System.currentTimeMillis()
                if (connection.status !in setOf("connected", "reconnecting")) break
                delay(if (connection.status == "reconnecting") 1_000L else 15_000L)
            }
        }
    }
}

/**
 * The chat's runtime state. Idle shows one compact row that opens on tap; work and approvals open it
 * on their own unless the reader closed it. While [imeVisible] the banner shrinks to its one row, and
 * an idle banner steps aside entirely so the conversation stays in view above the keyboard.
 * While a turn runs that row says where the agent is heading, so that the reader can steer it in time.
 */
@Composable
internal fun ChatRuntimeBanner(
    skin: ProviderChatSkin, connection: ConnectionStatus, lastSyncedAt: Long?, now: Long,
    cwd: String?, lastUpdated: String?, thread: HarnessThreadSummary? = null,
    items: List<ChatItem> = emptyList(), plan: List<PlanStep> = emptyList(), approvals: List<ApprovalRequest> = emptyList(),
    unread: Boolean = false, macLive: Boolean = false, activity: String? = null, usage: TurnTokenUsage? = null,
    imeVisible: Boolean = false,
) {
    val status = thread?.let { InboxRules.statusOf(it, emptySet()) }
    val reason = thread?.attention()
    val needsApproval = approvals.isNotEmpty() || reason == AttentionReason.Approval
    val runtime = RuntimeRules.status(connection, lastSyncedAt, now, needsApproval,
        status == AgentInboxStatus.Working || isRunningStatus(thread?.status) || macLive)
    val working = runtime == RuntimeStatus.Working
    val bannerStatus = when (runtime) {
        RuntimeStatus.NeedsApproval -> AgentInboxStatus.NeedsYou
        RuntimeStatus.Working -> AgentInboxStatus.Working
        RuntimeStatus.Idle -> if (reason != null) AgentInboxStatus.NeedsYou else AgentInboxStatus.Idle
        else -> AgentInboxStatus.Idle
    }
    val tone = StatusColors.ink(bannerStatus, skin.dark)
    val retryStarted = remember(connection) { System.currentTimeMillis() }
    val label = when (runtime) {
        RuntimeStatus.Offline -> stringResource(R.string.banner_offline)
        RuntimeStatus.Reconnecting -> if (connection.status == "connecting") stringResource(R.string.connection_connecting) else {
            val remaining = ((connection.retryInMs ?: 0uL).toLong() - (now - retryStarted).coerceAtLeast(0)).coerceAtLeast(0)
            stringResource(R.string.banner_reconnecting, (remaining + 999) / 1000, (connection.attempt ?: 1u).toInt())
        }
        RuntimeStatus.Stale -> stringResource(R.string.banner_stale, (now - (lastSyncedAt ?: now)) / 60_000)
        RuntimeStatus.Idle -> reason?.label() ?: stringResource(R.string.chat_banner_idle)
        else -> stringResource(R.string.status_working)
    }
    val activeTurnId = if (macLive) items.lastOrNull { it.turnId != null }?.turnId else thread?.activeTurnId
    val still = newestReplyIsStill(items)
    val direction = remember(runtime, items, skin.provider, activeTurnId, plan, approvals, thread?.status, macLive, activity, unread, still) {
        if (!working && runtime != RuntimeStatus.NeedsApproval) null
        else LiveDirectionRules.direction(items, skin.provider, activeTurnId,
            plan = if (macLive) LiveDirectionRules.planOf(activeTurnId, plan, items) else plan, approvals = approvals,
            waiting = !working, stopping = thread?.status == "stopping", activity = activity, unread = unread, still = still)
    }
    val goal = direction?.let { it.goal ?: it.notice?.let { notice -> stringResource(notice) } }
    val clock = remember(thread?.threadId, activeTurnId) { StepClock() }
    val step = remember(clock, direction, approvals) {
        val at = System.currentTimeMillis()
        // The thread can say that it waits before the request itself has arrived.
        val asked = GroupingText.millis(approvals.firstOrNull()?.createdAt).takeIf { it > 0 } ?: at
        if (direction == null) null else clock.at(direction.step, asked.takeIf { runtime == RuntimeStatus.NeedsApproval }, at)
    }
    // Keep routine progress to one line. Approval requests still open by default.
    var userExpanded by rememberSaveable(thread?.threadId) { mutableStateOf<Boolean?>(null) }
    val expanded = !imeVisible && (userExpanded ?: needsApproval)
    // Whether the total time and the plan get a line of their own.
    val below = goal == null || LiveDirectionRules.progressBelow(LocalDensity.current.fontScale)
    val lastActive = if (runtime == RuntimeStatus.Idle) relativeTime(lastUpdated, now) else null
    AnimatedVisibility(!(imeVisible && runtime == RuntimeStatus.Idle),
        enter = expandVertically() + fadeIn(), exit = shrinkVertically() + fadeOut()) {
        Surface(Modifier.fillMaxWidth(), color = StatusColors.of(bannerStatus).copy(alpha = .10f), contentColor = tone) {
            Column(Modifier.fillMaxWidth().animateContentSize()) {
                val toggleLabel = stringResource(if (expanded) R.string.banner_details_hide else R.string.banner_details_show)
                Row(Modifier.fillMaxWidth().clickable(enabled = !imeVisible, onClickLabel = toggleLabel) { userExpanded = !expanded }
                    .heightIn(min = 34.dp).padding(start = 16.dp, end = 10.dp, top = 5.dp, bottom = 5.dp),
                    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (runtime == RuntimeStatus.Idle || direction != null)
                        PulseDot(if (direction == null && reason == null) StatusColors.Done else StatusColors.of(bannerStatus), active = working)
                    Row(Modifier.weight(1f), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        if (direction == null) Text(label, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.labelLarge,
                            fontWeight = FontWeight.Bold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        else if (!expanded) {
                            val brief = if (direction.state == LiveState.Approval || direction.state == LiveState.Stopping) null
                                else MobileTranscript.briefGoal(direction.brief) ?: direction.notice?.let { stringResource(it) }
                            Text(brief ?: stringResource(direction.now, direction.agents), style = MaterialTheme.typography.labelLarge,
                                fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        } else if (goal == null) NowLine(direction, step, skin, heading = true)
                        else Text(goal, Modifier.weight(1f, fill = false), color = skin.ink, style = MaterialTheme.typography.bodyMedium,
                            fontWeight = FontWeight.SemiBold, maxLines = 2, overflow = TextOverflow.Ellipsis)
                        if (!expanded && lastActive != null) Text("· $lastActive", color = skin.inkMuted,
                            style = MaterialTheme.typography.labelSmall, maxLines = 1, softWrap = false)
                    }
                    // Up here it cannot be taken for the time of the running step.
                    if (expanded && !below) direction?.since?.let { Elapsed(it, skin.inkMuted) }
                    if (!imeVisible) Icon(if (expanded) Icons.Default.KeyboardArrowUp else Icons.Default.KeyboardArrowDown,
                        toggleLabel, Modifier.size(18.dp), tint = skin.inkMuted)
                }
                if (expanded) Column(Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, bottom = 7.dp),
                    verticalArrangement = Arrangement.spacedBy(3.dp)) {
                    if (direction != null && goal != null) Row(Modifier.fillMaxWidth().semantics(mergeDescendants = true) {},
                        Arrangement.spacedBy(8.dp), Alignment.CenterVertically) {
                        Row(Modifier.weight(1f), verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp)) { NowLine(direction, step, skin) }
                        if (!below) PlanCount(direction, skin)
                    }
                    if (direction != null && below && (direction.since != null || direction.plan != null)) Row(
                        horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                        direction.since?.let { Elapsed(it, skin.inkMuted) }
                        PlanCount(direction, skin)
                    }
                    if (macLive && working) Text(stringResource(R.string.chat_banner_working_mac), color = skin.inkMuted,
                        style = MaterialTheme.typography.labelSmall)
                    lastActive?.let {
                        Text(stringResource(R.string.chat_last_active, it), color = skin.inkMuted, style = MaterialTheme.typography.labelSmall)
                    }
                    RuntimeMetadata(usage, cwd, skin.inkMuted)
                }
            }
        }
    }
}

/** Longer than the pauses inside a reply: Antigravity's come in pieces, up to three seconds apart. */
private const val STILL_MS = 6_000L

/** True once nothing was added to the newest reply for a while. */
@Composable
private fun newestReplyIsStill(items: List<ChatItem>): Boolean {
    val reply = remember(items) { LiveDirectionRules.newestReply(items) }
    val key = reply?.let { it.id to it.text.length }
    // An old reply is still at once, also when its chat has only just been loaded.
    var quiet by remember(reply?.id) {
        mutableStateOf(key.takeIf { System.currentTimeMillis() - GroupingText.millis(reply?.timestamp) > STILL_MS })
    }
    LaunchedEffect(key) {
        delay(STILL_MS)
        quiet = key
    }
    return quiet == key
}

/** What happens now: the kind of step in the bar's colour, what it is about, and how long it has been running. */
@Composable
private fun RowScope.NowLine(direction: LiveDirection, step: RunningStep?, skin: ProviderChatSkin, heading: Boolean = false) {
    val small = MaterialTheme.typography.bodySmall
    Text(stringResource(direction.now, direction.agents), style = if (heading) MaterialTheme.typography.labelLarge else small,
        fontWeight = if (heading) FontWeight.Bold else FontWeight.Medium, maxLines = 1, overflow = TextOverflow.Ellipsis)
    val about = direction.about ?: direction.did?.let { stringResource(R.string.live_just_did, stepLabel(it)) } ?: direction.code
    if (about != null) Text(about, Modifier.weight(1f, fill = false), color = skin.inkMuted, style = small,
        fontFamily = if (direction.code != null) FontFamily.Monospace else null, maxLines = 1, overflow = TextOverflow.Ellipsis)
    if (direction.more > 0) Text(stringResource(R.string.live_more, direction.more), color = skin.inkMuted, style = small,
        maxLines = 1, overflow = TextOverflow.Ellipsis)
    if (step != null) key(step.id) { Elapsed(step.since, skin.inkMuted, from = 10) }
}

/** How far the plan is. */
@Composable
private fun PlanCount(direction: LiveDirection, skin: ProviderChatSkin) {
    direction.plan?.let {
        Text(stringResource(R.string.live_plan, it.done, it.total), color = skin.inkMuted,
            style = MaterialTheme.typography.labelSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

/** The time since [since], from its [from]th second on. It alone is drawn again every second, and only while the screen is visible. */
@Composable
private fun Elapsed(since: Long, color: Color, from: Long = 0) {
    val lifecycleOwner = LocalLifecycleOwner.current
    val seconds by produceState(LiveDirectionRules.elapsedSeconds(since, System.currentTimeMillis()), since, lifecycleOwner) {
        lifecycleOwner.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (true) {
                val now = System.currentTimeMillis()
                value = LiveDirectionRules.elapsedSeconds(since, now)
                delay(1_000 - (now - since).mod(1_000L))
            }
        }
    }
    // A screen reader would read a clock out over and over.
    if (seconds >= from) Text(durationLabel(seconds), Modifier.clearAndSetSemantics {}, color = color,
        style = MaterialTheme.typography.labelSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
}

/** The turn's token count in short form, such as "12.3K tokens", or null when none was reported. */
@Composable
private fun tokenCount(usage: TurnTokenUsage?): String? {
    val totalTokens = usage?.totalTokens ?: 0uL
    return when {
        totalTokens == 0uL -> null
        totalTokens >= 1_000_000_000uL -> stringResource(R.string.tokens_billions, totalTokens.toDouble() / 1e9)
        totalTokens >= 1_000_000uL -> stringResource(R.string.tokens_millions, totalTokens.toDouble() / 1e6)
        totalTokens >= 1_000uL -> stringResource(R.string.tokens_thousands, totalTokens.toDouble() / 1e3)
        else -> stringResource(R.string.tokens_units, totalTokens.toInt())
    }
}

@Composable
private fun RuntimeMetadata(usage: TurnTokenUsage?, cwd: String?, tone: Color) {
    val totalTokens = usage?.totalTokens ?: 0uL
    val cost = usage?.totalCostUsd?.takeIf { it.isFinite() && it >= 0.0 }
    val worktree = InboxRules.worktreeBadge(cwd)
    if (totalTokens == 0uL && cost == null && worktree == null) return
    Row(Modifier.horizontalScroll(rememberScrollState()), verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        tokenCount(usage)?.let { tokens ->
            // Codex reports its model's context window, so its count also reads as a share of it.
            val percent = TokenRules.contextPercent(totalTokens, usage?.modelContextWindow)
            Pill(if (percent != null) stringResource(R.string.tokens_context, tokens, percent) else tokens, tone)
        }
        // Claude prices each turn; the others report no cost.
        cost?.let { Pill(stringResource(R.string.tokens_cost, it), tone) }
        worktree?.let { WorktreeBadge(it) }
    }
}

// Share a single timer across the list, reading its state only where the date is rendered.
private val LocalHomeClock = staticCompositionLocalOf<State<Long>?> { null }

internal fun homeMinuteTicks(
    now: () -> Long = System::currentTimeMillis,
    pause: suspend (Long) -> Unit = { delay(it) },
) = flow {
    while (true) {
        emit(now())
        pause(60_000L)
    }
}

/** How long ago [timestamp] was, against [now]; under a minute reads "Just now" rather than "0 minutes ago". */
@Composable
private fun relativeTime(timestamp: String?, now: Long = LocalHomeClock.current?.value ?: System.currentTimeMillis()): String? {
    val then = remember(timestamp) {
        timestamp?.let { runCatching { OffsetDateTime.parse(it).toInstant().toEpochMilli() }.getOrNull() }
    } ?: return null
    // A Mac clock slightly ahead of the phone also lands here, rather than reading "in 0 minutes".
    if (now - then < 60_000L) return stringResource(R.string.just_now)
    return DateUtils.getRelativeTimeSpanString(then, now, DateUtils.MINUTE_IN_MILLIS,
        DateUtils.FORMAT_ABBREV_RELATIVE).toString()
}

/** [endpoint] without its host, which can carry the Mac's name, a tailnet or an IP address. */
private fun maskedEndpoint(endpoint: String): String =
    endpoint.substringBefore("://") + "://•••" + if (".ts.net" in endpoint) ".ts.net" else ""

@Composable
private fun ConnectionDialog(state: MobileUiState, session: SessionUi, onClose: () -> Unit, studio: NocapViewModel, onUnpair: () -> Unit) {
    val status = state.connection.status
    val korean = LocalConfiguration.current.locales[0].language == "ko"
    val paired by studio.deviceState.collectAsStateWithLifecycle()
    val quotasUi by studio.quotasUi.collectAsStateWithLifecycle()
    var showReminderIntervals by rememberSaveable { mutableStateOf(false) }
    val configured = (paired?.allEndpoints().orEmpty() + state.advertisedEndpoints.mapNotNull(PairingUriParser::validEndpointOrNull)).distinct()
    val endpoint = PairingUriParser.validEndpointOrNull(state.endpoint) ?: configured.firstOrNull()
    val allEndpoints = (listOfNotNull(endpoint) + configured).distinct()
    val fallbacks = configured.filterNot { it == endpoint }
    val shownAddress = { address: String -> if (quotasUi.privacy) maskedEndpoint(address) else address }
    val hasTailscaleCandidate = allEndpoints.any(PairingUriParser::isTailscaleEndpoint)
    val needsRepair = DrawerRules.needsRepair(state.connection)
    val reconnect = { onClose(); studio.reconnect() }
    val openPairing = { onClose(); studio.openPairing() }
    AlertDialog(onDismissRequest = onClose, title = {
        Column {
            Text(stringResource(R.string.connection))
            Text(versionLabel, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }, text = {
        Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            ComputerMenu(studio, onLeave = onClose)
            ConnectionPill(state.connection)
            endpoint?.let {
                Text(shownAddress(it), fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            if (hasTailscaleCandidate && status in setOf("reconnecting", "error", "repair_required")) {
                Text(if (korean) "Tailscale VPN이 켜져 있는지 확인하세요" else "Check that Tailscale VPN is ON",
                    style = MaterialTheme.typography.bodySmall, color = amber())
            }
            if (fallbacks.isNotEmpty()) {
                Text(if (korean) "대체 주소" else "Fallback endpoints", style = MaterialTheme.typography.labelMedium)
                Text(fallbacks.map(shownAddress).distinct().joinToString("\n"), fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            DrawerRules.grantSummary(session, state)?.let {
                Text(stringResource(it), style = MaterialTheme.typography.bodyMedium)
            }
            when (status) {
                "auth_revoked" -> Text(stringResource(R.string.revoked_detail))
                "update_required" -> Text(stringResource(R.string.update_required_detail))
                "error" -> state.connection.message?.let {
                    // Text that is not a known code is shown verbatim, so it could name a host or an account.
                    val verbatim = ErrorRules.resId(it) == null && ErrorRules.unknownCode(it) == null
                    Text(
                        if (quotasUi.privacy && verbatim) stringResource(R.string.connection_error) else errorText(it),
                        color = MaterialTheme.colorScheme.error,
                    )
                }
            }
            if (needsRepair) Text(stringResource(R.string.repair_banner_title), color = amber(), style = MaterialTheme.typography.bodyMedium)
            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
            Row(
                Modifier.fillMaxWidth()
                    .toggleable(quotasUi.backgroundKeepAlive, role = Role.Switch) { enabled ->
                        studio.updateMobileAlertPrefs(keepAlive = enabled)
                    }
                    .padding(vertical = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(
                        stringResource(R.string.keep_connection),
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Medium,
                    )
                    Text(
                        if (quotasUi.backgroundKeepAlive) {
                            if (korean) "켜짐 · 화면이 꺼져도 저전력 모드로 알림을 받습니다"
                            else "On · Stays connected in low-power mode for alerts while locked"
                        } else {
                            stringResource(R.string.keep_connection_off)
                        },
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                Switch(quotasUi.backgroundKeepAlive, onCheckedChange = null)
            }
            BatteryOptimizationButton(backgroundKeepAlive = quotasUi.backgroundKeepAlive)
            val reminderSummary = formatReminderLeadSummary(quotasUi.bankedResetReminderMinutes, korean)
            Row(
                Modifier.fillMaxWidth()
                    .toggleable(quotasUi.notifyBankedResetReminder, role = Role.Switch) { enabled ->
                        studio.updateBankedResetReminder(enabled)
                    }
                    .padding(vertical = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(
                        if (korean) "리셋권 Mac 오픈 리마인드 ($reminderSummary)"
                        else "Banked reset Mac-open reminders ($reminderSummary)",
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Medium,
                    )
                    Text(
                        if (quotasUi.notifyBankedResetReminder) {
                            val next = quotasUi.nextBankedResetReminderAtMs?.takeIf { it > System.currentTimeMillis() }?.let { nextAt ->
                                if (korean) " · 다음 ${humanTimeMillis(nextAt)}" else " · Next ${humanTimeMillis(nextAt)}"
                            }.orEmpty()
                            (if (korean) "켜짐 · 앱을 닫거나 연결이 끊겨도 리셋권 사용 전 Mac 오픈 알람"
                            else "On · Reminds you to open your Mac before a banked reset, even when closed or disconnected") + next
                        } else {
                            if (korean) "꺼짐 · 리셋권 자동 사용 전 휴대폰 리마인드 알람 끔"
                            else "Off · No phone reminders before a banked reset auto-redeems"
                        },
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                Switch(quotasUi.notifyBankedResetReminder, onCheckedChange = null)
            }
            AnimatedVisibility(visible = quotasUi.notifyBankedResetReminder) {
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    if (!quotasUi.notificationPermissionGranted) {
                        AssistChip(
                            onClick = studio::requestNotificationPermission,
                            label = { Text(if (korean) "휴대폰 알림 권한 허용하기" else "Allow notifications") },
                        )
                    }
                    AssistChip(
                        onClick = { showReminderIntervals = !showReminderIntervals },
                        label = { Text(if (korean) "알람 간격 설정" else "Customize intervals") },
                        trailingIcon = {
                            Icon(
                                if (showReminderIntervals) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                                contentDescription = if (showReminderIntervals) {
                                    if (korean) "접기" else "Collapse"
                                } else {
                                    if (korean) "펼치기" else "Expand"
                                },
                                modifier = Modifier.size(16.dp),
                            )
                        },
                    )
                    AnimatedVisibility(visible = showReminderIntervals) {
                        BankedResetReminderConfigurator(
                            ui = quotasUi,
                            onUpdate = { enabled, minutes -> studio.updateBankedResetReminder(enabled, minutes) },
                            onResetMinutes = studio::resetBankedReminderMinutesToDefault,
                            onSendTestBankedResetReminder = studio::sendTestBankedResetReminder,
                            onToggleMinute = studio::toggleBankedReminderMinute,
                            onAddMinute = studio::addBankedReminderMinute,
                        )
                    }
                    // The expanded configurator already ends with this prompt.
                    if (!showReminderIntervals) ExactAlarmAssist()
                }
            }
            when (status) {
                "auth_revoked" -> Button(enabled = !session.busy, modifier = Modifier.fillMaxWidth(), onClick = {
                    onClose()
                    studio.logout()
                }) { Text(stringResource(R.string.pair_again)) }
                "connected" -> OutlinedButton(enabled = !session.busy, modifier = Modifier.fillMaxWidth(), onClick = {
                    onClose()
                    studio.disconnect()
                }) { Text(stringResource(R.string.disconnect)) }
                "connecting", "reconnecting" -> {
                    OutlinedButton(enabled = !session.busy, modifier = Modifier.fillMaxWidth(), onClick = reconnect) {
                        Text(stringResource(R.string.reconnect_now))
                    }
                    TextButton(enabled = !session.busy, onClick = openPairing) { Text(stringResource(R.string.replace_with_qr)) }
                }
                "disconnected", "error", "repair_required" -> {
                    OutlinedButton(enabled = !session.busy, modifier = Modifier.fillMaxWidth(), onClick = reconnect) {
                        Text(stringResource(R.string.reconnect))
                    }
                    RescanButton(modifier = Modifier.fillMaxWidth(), onScan = openPairing)
                }
                else -> Unit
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
