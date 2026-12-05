package com.nocap.mobile.ui

import android.text.format.DateUtils
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.ArrowForward
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.ExpandLess
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material.icons.filled.History
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import java.time.OffsetDateTime
import kotlin.math.roundToInt
import kotlinx.coroutines.launch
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
        (item.kind == "tool_call" && item.toolName in editTools && item.status !in failed)

    /** The unified diff [item] contributes, or "" when it carries none. */
    fun diff(item: ChatItem): String = when (item.kind) {
        "diff", "file_change" -> item.diff ?: item.text
        "tool_call" -> if (isChange(item)) claudePatch(item) else ""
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

/** Search and grouping of the drawer's lists. */
internal object DrawerRules {
    fun folderName(cwd: String?): String? = cwd?.trim()?.trimEnd('/')?.substringAfterLast('/')?.takeIf { it.isNotEmpty() }

    /** The Mac's project name, else the folder the chat ran in. */
    fun projectLabel(row: RemoteRecentSession): String? = row.project?.trim()?.takeIf { it.isNotEmpty() } ?: folderName(row.cwd)

    fun terms(query: String): List<String> = query.lowercase().split(' ', '\t', '\n').filter { it.isNotEmpty() }

    /** Every term must appear in at least one of [fields]. */
    fun matches(terms: List<String>, vararg fields: String?): Boolean =
        terms.all { term -> fields.any { it != null && it.lowercase().contains(term) } }

    /** A dead tunnel address looks like any other outage to the core, so repeated failures offer a re-scan. */
    fun needsRepair(connection: ConnectionStatus): Boolean = when (connection.status) {
        "repair_required", "error" -> true
        "reconnecting" -> (connection.attempt ?: 0u) >= 3u
        else -> false
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun MainStudioScreen(state: MobileUiState, session: SessionUi, studio: NocapViewModel) {
    val drawer = rememberDrawerState(DrawerValue.Closed)
    val scope = rememberCoroutineScope()
    val drafts = rememberSaveableStateHolder()
    val status = state.connection.status
    val online = status == "connected"
    val effectiveAllowWrite = session.effectiveAllowWrite(state)
    val effectiveAllowApprovals = session.effectiveAllowApprovals(state)
    val canWrite = online && effectiveAllowWrite && !studio.commandPending
    val canApprove = online && effectiveAllowApprovals && !studio.commandPending
    // A read-only transcript of a Mac session takes the place of the selected chat while it is open.
    val preview = session.previewSource
    val previewProvider = preview?.providerKind
    val snapshot = state.activeSnapshot?.takeIf { preview == null && it.thread.threadId == state.selectedThreadId }
    val thread = if (preview != null) null else state.threads.find { it.threadId == state.selectedThreadId } ?: snapshot?.thread
    val capability = state.capabilities.find { it.provider == thread?.provider }
    // An open chat wears its provider's skin. With no chat open the screen, like the drawer, stays neutral zinc.
    val dark = isSystemInDarkTheme()
    val skin = (previewProvider ?: thread?.provider)?.let { remember(it, dark) { providerChatSkin(it, dark) } }
    val neutral = MaterialTheme.colorScheme
    val chatColors = remember(skin, neutral) { skin?.colorScheme(neutral) ?: neutral }
    val canvas by animateColorAsState(skin?.canvas ?: neutral.background, tween(240), label = "canvas")
    val topBar by animateColorAsState(skin?.topBar ?: neutral.background, tween(240), label = "topBar")
    // null is closed, "" lets the dialog pick the provider, otherwise a Provider name from a quick-start card.
    var newChat by rememberSaveable { mutableStateOf<String?>(null) }
    var preferences by rememberSaveable { mutableStateOf(false) }
    var confirmUnpair by rememberSaveable { mutableStateOf(false) }
    var showDiff by rememberSaveable(thread?.threadId) { mutableStateOf(false) }
    var reviewThread by rememberSaveable { mutableStateOf<String?>(null) }
    val approvals = snapshot?.pendingApprovals.orEmpty()
    val closeDrawer: () -> Unit = { scope.launch { drawer.close() } }
    BackHandler(enabled = preview != null, onBack = studio::closeSessionPreview)
    BackHandler(enabled = drawer.isOpen, onBack = closeDrawer)

    // A resumed chat keeps the drawer open on its progress row until the Mac has opened it.
    val opening = studio.opening
    var wasOpening by remember { mutableStateOf(false) }
    LaunchedEffect(opening) {
        if (wasOpening && !opening && studio.createAck?.ok == true) drawer.close()
        wasOpening = opening
    }

    // Codex reports one diff per turn. Claude and Antigravity report edits as items (Claude as
    // Edit/Write tool calls), so the latest turn's items stand in when there is no turn diff.
    val items = snapshot?.items.orEmpty()
    val diffs = remember(snapshot?.latestDiff, items.filter(ChangeRules::isChange).map { Triple(it.id, it.status, (it.diff ?: it.text).length) }) {
        val turnDiff = snapshot?.latestDiff?.takeIf { it.isNotBlank() }
        if (turnDiff != null) listOf<Pair<String?, String>>(null to turnDiff) else ChangeRules.latestTurn(items)
    }
    val changedLines = remember(diffs) { diffs.sumOf { DiffRules.summarize(it.second).changed } }
    val workspaces = remember(state.recentCwds, state.threads, state.recentSessions) {
        WorkspaceRules.merge(state.recentCwds, state.threads, state.recentSessions)
    }
    val rejected = state.lastCommandAck?.takeUnless { it.ok }
    val problem = (session.error ?: state.lastError ?: rejected?.let { it.error ?: stringResource(R.string.command_declined) }
        ?: thread?.lastError)?.takeUnless { it == studio.dismissedProblem }
    val needsRepair = DrawerRules.needsRepair(state.connection)

    ModalNavigationDrawer(drawerState = drawer, drawerContent = {
        ModalDrawerSheet(modifier = Modifier.widthIn(max = 340.dp)) {
            StudioDrawer(state, session, studio, selected = thread?.threadId, allowWrite = effectiveAllowWrite, canWrite = canWrite,
                problem = problem, onClose = closeDrawer, onNavigate = { reviewThread = null },
                onNewChat = {
                    closeDrawer()
                    newChat = ""
                },
                onPreferences = {
                    closeDrawer()
                    preferences = true
                }, onUnpair = { confirmUnpair = true })
        }
    }) {
        MaterialTheme(colorScheme = chatColors) {
            CompositionLocalProvider(LocalChatSkin provides skin) {
                // The activity pads this screen inside the system bars. Painting past the bounds
                // carries the provider's canvas under the status and navigation bars as well.
                Scaffold(Modifier.fillMaxSize().drawBehind {
                    drawRect(canvas, Offset(-size.width, -size.height), Size(size.width * 3, size.height * 3))
                }, containerColor = canvas, contentColor = skin?.ink ?: neutral.onBackground,
                    contentWindowInsets = WindowInsets(0, 0, 0, 0),
                    topBar = {
                        Column {
                            TopAppBar(
                                title = {
                                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                                        (previewProvider ?: thread?.provider)?.let { ProviderEmblem(it, size = 26.dp, dark = dark) }
                                        Column {
                                            Text((preview?.title ?: thread?.title)?.let { displayTitle(it) } ?: "nocap", maxLines = 1,
                                                overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleMedium,
                                                fontFamily = skin?.titleFont, fontWeight = if (skin == null) null else FontWeight.SemiBold)
                                            if (thread != null && skin != null) ThreadStatusLine(thread, skin)
                                            if (preview != null && skin != null) PreviewStatusLine(preview, skin)
                                        }
                                    }
                                },
                                navigationIcon = {
                                    if (preview != null) IconButton(onClick = studio::closeSessionPreview) {
                                        Icon(Icons.AutoMirrored.Filled.ArrowBack, stringResource(R.string.close))
                                    } else IconButton(onClick = { scope.launch { drawer.open() } }) {
                                        Icon(Icons.Default.Menu, stringResource(R.string.open_menu))
                                    }
                                },
                                actions = {
                                    // Read-only pairings are explained where the composer would be; this one still needs saying.
                                    if (!effectiveAllowWrite && effectiveAllowApprovals) Pill(stringResource(R.string.approvals_only), amber())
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
                                colors = TopAppBarDefaults.topAppBarColors(containerColor = topBar, scrolledContainerColor = topBar,
                                    navigationIconContentColor = MaterialTheme.colorScheme.onBackground,
                                    titleContentColor = MaterialTheme.colorScheme.onBackground,
                                    actionIconContentColor = MaterialTheme.colorScheme.onBackground),
                            )
                            QuotaStrip(state.cookOrder)
                            HorizontalDivider()
                        }
                    }) { bars ->
                    Column(Modifier.fillMaxSize().padding(bars)) {
                        if (!online) Row(Modifier.fillMaxWidth().padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                            ConnectionPill(state.connection)
                            Spacer(Modifier.weight(1f))
                            // A button fill is not always readable as bare text, so these take the skin's text accent.
                            val action = ButtonDefaults.textButtonColors(contentColor = skin?.accentInk ?: MaterialTheme.colorScheme.primary)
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
                        if (status == "update_required") {
                            Notice(listOfNotNull(stringResource(R.string.update_required_detail), state.connection.message).joinToString("\n"), amber())
                        }
                        if (problem != null) {
                            Surface(Modifier.fillMaxWidth(), color = MaterialTheme.colorScheme.errorContainer,
                                contentColor = MaterialTheme.colorScheme.onErrorContainer) {
                                Row(Modifier.padding(start = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                                    Text(errorText(problem), Modifier.weight(1f).padding(vertical = 6.dp), style = MaterialTheme.typography.bodySmall)
                                    IconButton(onClick = { studio.dismissError(problem) }) {
                                        Icon(Icons.Default.Close, stringResource(R.string.dismiss), Modifier.size(18.dp))
                                    }
                                }
                            }
                        }
                        // A new, resumed or continued chat can take the Mac a while to start.
                        if (opening) OpeningBar()
                        val waiting = state.threads.firstOrNull { it.pendingApprovalCount > 0uL && it.threadId != thread?.threadId }
                        if (approvals.isEmpty() && waiting != null) {
                            Surface(onClick = {
                                reviewThread = waiting.threadId
                                studio.selectThread(waiting.threadId)
                            }, modifier = Modifier.fillMaxWidth(), color = amber().copy(alpha = .16f), contentColor = amber()) {
                                Text(stringResource(R.string.approval_waiting_elsewhere, displayTitle(waiting.title)), Modifier.padding(12.dp),
                                    maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.labelLarge)
                            }
                        }
                        if (preview != null && previewProvider != null && skin != null) {
                            key(preview.rowKey) {
                                SessionPreview(preview, previewProvider, session.previewTranscript, session.previewError, skin,
                                    effectiveAllowWrite, canWrite, onRetry = { studio.openSessionPreview(preview) },
                                    onContinue = { studio.continueInCli(it) })
                            }
                        } else if (thread == null || skin == null) {
                            EmptyState(online, state.threads.isNotEmpty(), canWrite, effectiveAllowWrite, state.capabilities,
                                state.cookOrder.minByOrNull { it.rank }?.provider, Modifier.weight(1f),
                                onOpenMenu = { scope.launch { drawer.open() } }) { newChat = it?.name.orEmpty() }
                        } else {
                            key(thread.threadId) { ChatCanvas(snapshot, skin, Modifier.weight(1f)) }
                            if (approvals.isNotEmpty()) {
                                Surface(onClick = { reviewThread = thread.threadId }, modifier = Modifier.fillMaxWidth(),
                                    color = amber().copy(alpha = .16f), contentColor = amber()) {
                                    Text(stringResource(R.string.approval_review, approvals.size), Modifier.padding(12.dp),
                                        style = MaterialTheme.typography.labelLarge)
                                }
                            }
                            UnavailableBanner(capability)
                            val liveSettings = capability?.supportsLiveSettings == true
                            drafts.SaveableStateProvider(thread.threadId) {
                                var nextTurnSettings by rememberSaveable(thread.settings, stateSaver = providerSettingsSaver) { mutableStateOf(thread.settings) }
                                Composer(thread, capability, effectiveAllowWrite, canWrite,
                                    settings = if (liveSettings) thread.settings else nextTurnSettings,
                                    turnSettings = if (liveSettings) null else nextTurnSettings, rateLimit = snapshot?.rateLimit,
                                    onSettings = { if (liveSettings) studio.updateSettings(thread.threadId, it) else nextTurnSettings = it },
                                    studio = studio, skin = skin)
                            }
                        }
                    }
                }

                // Sheets opened from a chat belong to it, so they wear its skin too.
                if (showDiff) DiffBottomSheet(diffs, skin) { showDiff = false }
                if (reviewThread != null && reviewThread == thread?.threadId && snapshot != null) {
                    ApprovalBottomSheet(approvals, effectiveAllowApprovals, canApprove, onDismiss = {
                        reviewThread = null
                        studio.closeApproval()
                    }, submitted = studio.submittedApproval?.takeIf { it.threadId == reviewThread },
                        ack = studio.commandFor("approval")?.ack, skin = skin, onResolve = studio::resolveApproval)
                }
            }
        }
    }

    newChat?.let { choice ->
        NewThreadDialog(state.capabilities, state.cookOrder, workspaces, Provider.entries.find { it.name == choice }, canWrite,
            studio.createAck, { newChat = null }, studio::createThread, allowApprovals = effectiveAllowApprovals, opening = opening)
    }
    if (preferences) ConnectionDialog(state, session, onClose = { preferences = false }, studio)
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
 * Live chats and the Mac's recent sessions. The search box and the provider chips
 * narrow both lists, and each chip counts what it would show, so all three
 * providers are visible at a glance. Recent sessions are grouped by project.
 */
@Composable
private fun StudioDrawer(
    state: MobileUiState, session: SessionUi, studio: NocapViewModel, selected: String?, allowWrite: Boolean, canWrite: Boolean,
    problem: String?, onClose: () -> Unit, onNavigate: () -> Unit, onNewChat: () -> Unit, onPreferences: () -> Unit, onUnpair: () -> Unit,
) {
    val context = LocalContext.current
    var query by rememberSaveable { mutableStateOf("") }
    var filter by rememberSaveable { mutableStateOf<String?>(null) }
    var collapsed by rememberSaveable { mutableStateOf(listOf<String>()) }
    var confirmClose by rememberSaveable { mutableStateOf<String?>(null) }
    val terms = remember(query) { DrawerRules.terms(query) }
    // Rows are keyed by id, and a repeated key crashes a lazy list.
    // The Mac should never repeat one, but the list must not depend on that.
    val live = remember(state.threads, terms) {
        state.threads.distinctBy { it.threadId }
            .filter { DrawerRules.matches(terms, it.title, it.cwd, it.provider.label) }
    }
    // A session that is already live is listed once, as the live chat.
    val recent = remember(state.recentSessions, state.threads, terms) {
        state.recentSessions.distinctBy { it.provider to it.id }
            .filter { state.threads.liveThreadFor(it) == null && DrawerRules.matches(terms, it.title, it.project, it.cwd) }
    }
    val shownLive = live.filter { filter == null || it.provider.name == filter }
    val shownRecent = recent.filter { filter == null || it.providerKind?.name == filter }
    // In recency order of each project's newest session. A search shows a flat list of matches.
    val groups = remember(shownRecent) { shownRecent.groupBy { DrawerRules.projectLabel(it).orEmpty() }.toList() }
    val grouped = terms.isEmpty() && groups.size > 1
    val refused = studio.createAck?.takeUnless { it.ok }

    Column(Modifier.fillMaxHeight().padding(12.dp)) {
        Row(Modifier.fillMaxWidth().padding(8.dp), horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically) {
            // The wordmark leads back to the start screen and its quick-start cards.
            Text("nocap", Modifier.clickable {
                onNavigate()
                studio.showHome()
                onClose()
            }, style = MaterialTheme.typography.headlineSmall, fontWeight = FontWeight.Black)
            ConnectionPill(state.connection)
        }
        Button(onClick = onNewChat, enabled = canWrite, modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp)) {
            Icon(Icons.Default.Add, null, Modifier.size(18.dp))
            Spacer(Modifier.width(6.dp))
            Text(stringResource(R.string.new_chat))
        }
        if (!allowWrite) ReadOnlyHint()
        OutlinedTextField(query, { query = it }, Modifier.fillMaxWidth().padding(bottom = 6.dp), singleLine = true,
            placeholder = { Text(stringResource(R.string.search_chats), maxLines = 1, overflow = TextOverflow.Ellipsis) },
            leadingIcon = { Icon(Icons.Default.Search, null, Modifier.size(18.dp)) },
            trailingIcon = {
                if (query.isNotEmpty()) IconButton(onClick = { query = "" }) {
                    Icon(Icons.Default.Close, stringResource(R.string.dismiss), Modifier.size(18.dp))
                }
            }, shape = MaterialTheme.shapes.large, textStyle = MaterialTheme.typography.bodyMedium)
        Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            FilterChip(filter == null, { filter = null },
                label = { Text(stringResource(R.string.filter_all) + " " + (live.size + recent.size)) })
            for (provider in Provider.entries) {
                val count = live.count { it.provider == provider } + recent.count { it.providerKind == provider }
                FilterChip(filter == provider.name, { filter = provider.name.takeUnless { it == filter } },
                    label = { Text(provider.shortLabel() + " " + count) }, leadingIcon = { BrandDot(provider) })
            }
        }
        // The drawer covers the banner on the chat screen, so a refusal is repeated here.
        if (problem != null) Text(errorText(problem), Modifier.padding(horizontal = 8.dp, vertical = 6.dp),
            color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall)
        LazyColumn(Modifier.weight(1f)) {
            item(key = "live-header") { SectionLabel(stringResource(R.string.drawer_live)) }
            if (shownLive.isEmpty()) item(key = "live-empty") { DrawerNote(stringResource(R.string.drawer_live_empty)) }
            // The Rust snapshot already pins approval and running threads.
            items(shownLive, key = { "live:" + it.threadId }) { row ->
                val busy = row.pendingApprovalCount > 0uL || row.status in setOf("needs_approval", "running", "stopping")
                NavigationDrawerItem(selected = row.threadId == selected, label = {
                    Column(Modifier.padding(vertical = 5.dp)) {
                        Text(displayTitle(row.title), maxLines = 1, overflow = TextOverflow.Ellipsis)
                        Text(listOfNotNull(row.provider.label, DrawerRules.folderName(row.cwd)).joinToString(" · "),
                            color = row.provider.accent(), style = MaterialTheme.typography.labelSmall, maxLines = 1,
                            overflow = TextOverflow.Ellipsis)
                    }
                }, badge = {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        when {
                            row.pendingApprovalCount > 0uL || row.status == "needs_approval" ->
                                Pill(stringResource(R.string.needs_approval), amber())
                            row.status == "running" -> Pill(stringResource(R.string.thread_running), row.provider.accent(), dot = true)
                            row.status == "stopping" -> Text(stringResource(R.string.thread_stopping), style = MaterialTheme.typography.labelSmall)
                        }
                        // Closing ends the live thread only; the session stays in the Mac's history.
                        if (allowWrite) {
                            if (studio.closingThread == row.threadId) {
                                Box(Modifier.size(40.dp), contentAlignment = Alignment.Center) {
                                    CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                                }
                            } else IconButton(enabled = canWrite, modifier = Modifier.size(40.dp), onClick = {
                                if (busy) confirmClose = row.threadId else studio.closeThread(row.threadId)
                            }) { Icon(Icons.Default.Close, stringResource(R.string.close_chat), Modifier.size(18.dp)) }
                        }
                    }
                }, onClick = {
                    onNavigate()
                    studio.selectThread(row.threadId)
                    onClose()
                })
            }
            item(key = "recent-header") { SectionLabel(stringResource(R.string.drawer_recent), Modifier.padding(top = 10.dp)) }
            if (shownRecent.isEmpty()) item(key = "recent-empty") { DrawerNote(stringResource(R.string.drawer_recent_empty)) }
            for ((project, rows) in groups) {
                val folded = grouped && project in collapsed
                if (grouped) item(key = "project:$project") {
                    ProjectHeader(project.ifEmpty { "—" }, rows.size, folded) {
                        collapsed = if (folded) collapsed - project else collapsed + project
                    }
                }
                if (!folded) items(rows, key = { "recent:" + it.rowKey }) { row ->
                    val target = studio.resumeTarget == row.rowKey
                    RecentRow(row, enabled = row.providerKind != null && !studio.commandPending, showProject = !grouped,
                        opening = target && studio.opening, problem = refused?.takeIf { target }?.let { it.error ?: stringResource(R.string.command_declined) }) {
                        onNavigate()
                        when {
                            // Resuming starts a thread on the Mac, which a read-only pairing may not do. Say so.
                            row.cliResumable && !allowWrite ->
                                Toast.makeText(context, R.string.read_only_hint, Toast.LENGTH_SHORT).show()
                            // A transcript opens at once; a resumed chat keeps its progress row in view until the Mac answers.
                            studio.resumeSession(row) && !studio.opening -> onClose()
                        }
                    }
                }
            }
        }
        HorizontalDivider()
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            TextButton(onClick = onPreferences) { Text(stringResource(R.string.connection)) }
            TextButton(enabled = !session.busy, onClick = onUnpair,
                colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error)) {
                Text(stringResource(R.string.unpair))
            }
        }
    }

    // A chat that is still working is not closed on a stray tap.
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

/** Why the new-chat button is off and a tap on a Mac session will not resume it. */
@Composable
private fun ReadOnlyHint() {
    Row(Modifier.fillMaxWidth().padding(start = 8.dp, end = 8.dp, bottom = 8.dp), verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Icon(Icons.Default.Lock, null, Modifier.size(16.dp), tint = amber())
        Text(stringResource(R.string.read_only_hint), color = amber(), style = MaterialTheme.typography.bodySmall)
    }
}

@Composable
private fun ProjectHeader(project: String, count: Int, folded: Boolean, onToggle: () -> Unit) {
    Surface(onClick = onToggle, modifier = Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.small, color = Color.Transparent) {
        Row(Modifier.padding(start = 12.dp, end = 12.dp, top = 8.dp, bottom = 2.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            Text(project, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold,
                maxLines = 1, overflow = TextOverflow.Ellipsis, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Text(count.toString(), style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Spacer(Modifier.weight(1f))
            Icon(if (folded) Icons.Default.ExpandMore else Icons.Default.ExpandLess, null, Modifier.size(16.dp),
                tint = MaterialTheme.colorScheme.onSurfaceVariant)
        }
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
private fun SectionLabel(text: String, modifier: Modifier = Modifier) {
    Text(text, modifier.padding(horizontal = 8.dp, vertical = 8.dp), style = MaterialTheme.typography.labelLarge,
        color = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
private fun DrawerNote(text: String) {
    Text(text, Modifier.padding(horizontal = 8.dp, vertical = 6.dp), style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant)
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
private fun ThreadStatusLine(thread: HarnessThreadSummary, skin: ProviderChatSkin) {
    val tone = if (skin.accentInk == skin.ink) skin.inkMuted else skin.accentInk
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(thread.provider.label, color = tone, style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold)
        if (thread.status == "running") {
            CircularProgressIndicator(Modifier.size(10.dp), strokeWidth = 1.5.dp, color = tone)
        }
        threadStatusLabel(thread.status)?.let {
            Text(it, style = MaterialTheme.typography.labelSmall, color = when (thread.status) {
                "needs_approval" -> amber()
                "error" -> MaterialTheme.colorScheme.error
                else -> skin.inkMuted
            })
        }
    }
}

private fun relativeTime(timestamp: String?): String? {
    val then = timestamp?.let { runCatching { OffsetDateTime.parse(it).toInstant().toEpochMilli() }.getOrNull() } ?: return null
    return DateUtils.getRelativeTimeSpanString(then, System.currentTimeMillis(), DateUtils.MINUTE_IN_MILLIS,
        DateUtils.FORMAT_ABBREV_RELATIVE).toString()
}

@Composable
private fun RecentRow(
    row: RemoteRecentSession, enabled: Boolean, showProject: Boolean, opening: Boolean, problem: String?, onOpen: () -> Unit,
) {
    val provider = row.providerKind
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    Surface(onClick = onOpen, enabled = enabled, modifier = Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.extraLarge,
        color = Color.Transparent) {
        Row(Modifier.padding(horizontal = 16.dp, vertical = 9.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(displayTitle(row.title), Modifier.weight(1f, fill = false), maxLines = 1, overflow = TextOverflow.Ellipsis,
                        color = MaterialTheme.colorScheme.onSurface.copy(alpha = if (enabled || opening) 1f else .5f))
                    // The desktop app's own chat: it opens as a transcript and continues in a new CLI chat.
                    if (!row.cliResumable) Pill(stringResource(R.string.desktop_only_badge), muted)
                }
                Row(horizontalArrangement = Arrangement.spacedBy(5.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(provider?.label ?: row.provider, color = provider?.accent() ?: muted,
                        style = MaterialTheme.typography.labelSmall, maxLines = 1)
                    val detail = listOfNotNull(DrawerRules.projectLabel(row).takeIf { showProject },
                        remember(row.updatedAt) { relativeTime(row.updatedAt) }).joinToString(" · ")
                    if (detail.isNotEmpty()) Text("· $detail", style = MaterialTheme.typography.labelSmall, maxLines = 1,
                        overflow = TextOverflow.Ellipsis, color = muted)
                }
                val snippet = remember(row.preview) { row.preview?.lineSequence()?.firstOrNull { it.isNotBlank() }?.trim() }
                when {
                    opening -> {
                        Text(stringResource(R.string.opening_chat), style = MaterialTheme.typography.labelSmall, color = muted)
                        LinearProgressIndicator(Modifier.fillMaxWidth().padding(top = 2.dp))
                    }
                    problem != null -> Text(errorText(problem), style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.error)
                    snippet != null -> Text(snippet, style = MaterialTheme.typography.bodySmall, maxLines = 1,
                        overflow = TextOverflow.Ellipsis, color = muted.copy(alpha = .8f))
                }
            }
            Icon(if (row.cliResumable) Icons.Default.History else Icons.Default.Visibility, stringResource(R.string.resume),
                Modifier.size(18.dp), tint = muted.copy(alpha = if (enabled) 1f else .4f))
        }
    }
}

@Composable
private fun EmptyState(
    online: Boolean, hasThreads: Boolean, canWrite: Boolean, allowWrite: Boolean, capabilities: List<ProviderCapabilities>,
    first: Provider?, modifier: Modifier = Modifier, onOpenMenu: () -> Unit, onNew: (Provider?) -> Unit,
) {
    Column(modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(horizontal = 20.dp, vertical = 24.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp, Alignment.CenterVertically), horizontalAlignment = Alignment.CenterHorizontally) {
        Text(stringResource(if (online) R.string.empty_title else R.string.empty_offline_title),
            style = MaterialTheme.typography.headlineSmall, textAlign = TextAlign.Center)
        Text(stringResource(when {
            !online -> R.string.empty_offline_body
            !allowWrite -> R.string.read_only_notice
            else -> R.string.empty_body
        }), color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center, style = MaterialTheme.typography.bodyMedium)
        Button(onClick = { onNew(null) }, enabled = canWrite, shape = MaterialTheme.shapes.large,
            modifier = Modifier.widthIn(max = 420.dp).fillMaxWidth().heightIn(min = 54.dp)) {
            Icon(Icons.Default.Add, null)
            Spacer(Modifier.width(8.dp))
            Text(stringResource(R.string.new_chat_start), style = MaterialTheme.typography.titleMedium)
        }
        for (provider in Provider.entries) {
            val capability = capabilities.find { it.provider == provider }
            val ready = capability?.available == true
            val brand = provider.brand
            Surface(onClick = { onNew(provider) }, enabled = canWrite && ready, shape = MaterialTheme.shapes.large,
                color = MaterialTheme.colorScheme.surface, border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
                modifier = Modifier.widthIn(max = 420.dp).fillMaxWidth()) {
                Row(Modifier.drawBehind { drawRect(brand.copy(alpha = if (ready) 1f else .35f), size = Size(4.dp.toPx(), size.height)) }
                    .padding(start = 18.dp, end = 12.dp, top = 12.dp, bottom = 12.dp),
                    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            Text(provider.label, style = MaterialTheme.typography.titleSmall,
                                color = provider.accent().copy(alpha = if (ready) 1f else .5f))
                            if (provider == first) Pill(stringResource(R.string.cook_first), provider.accent())
                        }
                        Text(stringResource(when {
                            capability != null && !ready -> R.string.quick_unavailable
                            provider == Provider.Codex -> R.string.quick_codex
                            provider == Provider.Claude -> R.string.quick_claude
                            else -> R.string.quick_antigravity
                        }), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                    Icon(Icons.AutoMirrored.Filled.ArrowForward, null, Modifier.size(18.dp),
                        tint = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = if (canWrite && ready) 1f else .35f))
                }
            }
        }
        TextButton(onClick = onOpenMenu) {
            Text(stringResource(if (hasThreads) R.string.empty_open_chats else R.string.empty_open_recent))
        }
    }
}

@Composable
private fun ConnectionDialog(state: MobileUiState, session: SessionUi, onClose: () -> Unit, studio: NocapViewModel) {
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
                "error" -> state.connection.message?.let { Text(it, color = MaterialTheme.colorScheme.error) }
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
    }, confirmButton = { TextButton(onClick = onClose) { Text(stringResource(R.string.close)) } })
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
