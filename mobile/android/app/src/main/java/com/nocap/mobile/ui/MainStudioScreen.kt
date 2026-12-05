package com.nocap.mobile.ui

import android.text.format.DateUtils
import androidx.activity.compose.BackHandler
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowForward
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.History
import androidx.compose.material.icons.filled.Menu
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

// Titles a harness gives a thread before it has a real one. They only repeat the provider name.
private val placeholderTitles = setOf("", "openai codex", "codex", "claude code", "claude", "antigravity", "agy", "new chat", "untitled")

@Composable
private fun displayTitle(title: String) =
    if (title.trim().lowercase() in placeholderTitles) stringResource(R.string.new_chat) else title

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
    val snapshot = state.activeSnapshot?.takeIf { it.thread.threadId == state.selectedThreadId }
    val thread = state.threads.find { it.threadId == state.selectedThreadId } ?: snapshot?.thread
    val capability = state.capabilities.find { it.provider == thread?.provider }
    // An open chat wears its provider's skin. With no chat open the screen, like the drawer, stays neutral zinc.
    val dark = isSystemInDarkTheme()
    val skin = thread?.provider?.let { remember(it, dark) { providerChatSkin(it, dark) } }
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
    var recentFilter by rememberSaveable { mutableStateOf<String?>(null) }
    val approvals = snapshot?.pendingApprovals.orEmpty()
    val closeDrawer: () -> Unit = { scope.launch { drawer.close() } }
    BackHandler(enabled = drawer.isOpen, onBack = closeDrawer)

    // Codex reports one diff per turn. Claude and Antigravity report edits as items,
    // so the latest turn's items stand in when there is no turn diff.
    val changes = snapshot?.items.orEmpty().filter { it.kind == "diff" || it.kind == "file_change" }
    val diffs = remember(snapshot?.latestDiff, changes.map { it.id to (it.diff ?: it.text).length }) {
        val turnDiff = snapshot?.latestDiff?.takeIf { it.isNotBlank() }
        if (turnDiff != null) listOf<Pair<String?, String>>(null to turnDiff) else {
            val filled = changes.filter { (it.diff ?: it.text).isNotBlank() }
            val turn = filled.lastOrNull()?.turnId
            filled.filter { it.turnId == turn }.map { it.title to (it.diff ?: it.text) }
        }
    }
    val changedLines = remember(diffs) { diffs.sumOf { DiffRules.summarize(it.second).changed } }
    val workspaces = remember(state.threads, state.recentSessions) {
        (state.threads.sortedByDescending { it.updatedAt }.mapNotNull { it.cwd } + state.recentSessions.mapNotNull { it.cwd })
            .map { it.trim() }.filter { it.isNotEmpty() }.distinct().take(8)
    }

    ModalNavigationDrawer(drawerState = drawer, drawerContent = {
        ModalDrawerSheet(modifier = Modifier.widthIn(max = 340.dp)) {
            Column(Modifier.fillMaxHeight().padding(12.dp)) {
                Row(Modifier.fillMaxWidth().padding(8.dp), horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically) {
                    Text("nocap", style = MaterialTheme.typography.headlineSmall, fontWeight = FontWeight.Black)
                    ConnectionPill(state.connection)
                }
                Button(onClick = {
                    closeDrawer()
                    newChat = ""
                }, enabled = canWrite, modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp)) {
                    Icon(Icons.Default.Add, null, Modifier.size(18.dp))
                    Spacer(Modifier.width(6.dp))
                    Text(stringResource(R.string.new_chat))
                }
                // Rows are keyed by provider and id, and a repeated key crashes a lazy list.
                // The Mac should never repeat one, but the list must not depend on that.
                val recent = state.recentSessions.filter { recentFilter == null || it.providerKind?.name == recentFilter }
                    .distinctBy { it.provider to it.id }
                val live = state.threads.distinctBy { it.threadId }
                LazyColumn(Modifier.weight(1f)) {
                    item(key = "live-header") { SectionLabel(stringResource(R.string.drawer_live)) }
                    if (live.isEmpty()) item(key = "live-empty") { DrawerNote(stringResource(R.string.drawer_live_empty)) }
                    // The Rust snapshot already pins approval and running threads.
                    items(live, key = { "live:" + it.threadId }) { row ->
                        NavigationDrawerItem(selected = row.threadId == thread?.threadId, label = {
                            Column(Modifier.padding(vertical = 5.dp)) {
                                Text(displayTitle(row.title), maxLines = 1, overflow = TextOverflow.Ellipsis)
                                Text(row.provider.label, color = row.provider.accent(), style = MaterialTheme.typography.labelSmall)
                            }
                        }, badge = {
                            when {
                                row.pendingApprovalCount > 0uL || row.status == "needs_approval" ->
                                    Pill(stringResource(R.string.needs_approval), amber())
                                row.status == "running" -> Pill(stringResource(R.string.thread_running), row.provider.accent(), dot = true)
                                row.status == "stopping" -> Text(stringResource(R.string.thread_stopping), style = MaterialTheme.typography.labelSmall)
                            }
                        }, onClick = {
                            reviewThread = null
                            studio.selectThread(row.threadId)
                            closeDrawer()
                        })
                    }
                    item(key = "recent-header") {
                        Column {
                            SectionLabel(stringResource(R.string.drawer_recent), Modifier.padding(top = 10.dp))
                            Row(Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 6.dp),
                                horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                FilterChip(recentFilter == null, { recentFilter = null }, label = { Text(stringResource(R.string.filter_all)) })
                                for (provider in Provider.entries) {
                                    FilterChip(recentFilter == provider.name, { recentFilter = provider.name }, label = { Text(provider.shortLabel()) },
                                        leadingIcon = { BrandDot(provider) })
                                }
                            }
                        }
                    }
                    if (recent.isEmpty()) item(key = "recent-empty") { DrawerNote(stringResource(R.string.drawer_recent_empty)) }
                    items(recent, key = { "recent:${it.provider}:${it.id}" }) { row ->
                        RecentRow(row, enabled = canWrite && row.providerKind != null) {
                            reviewThread = null
                            if (studio.resumeSession(row)) closeDrawer()
                        }
                    }
                }
                HorizontalDivider()
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                    TextButton(onClick = {
                        closeDrawer()
                        preferences = true
                    }) { Text(stringResource(R.string.connection)) }
                    TextButton(enabled = !session.busy, onClick = { confirmUnpair = true },
                        colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error)) {
                        Text(stringResource(R.string.unpair))
                    }
                }
            }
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
                                        if (thread != null) ProviderEmblem(thread.provider, size = 26.dp, dark = dark)
                                        Column {
                                            Text(thread?.let { displayTitle(it.title) } ?: "nocap", maxLines = 1, overflow = TextOverflow.Ellipsis,
                                                style = MaterialTheme.typography.titleMedium, fontFamily = skin?.titleFont,
                                                fontWeight = if (skin == null) null else FontWeight.SemiBold)
                                            if (thread != null && skin != null) ThreadStatusLine(thread, skin)
                                        }
                                    }
                                },
                                navigationIcon = {
                                    IconButton(onClick = { scope.launch { drawer.open() } }) {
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
                                "disconnected", "error" -> TextButton(enabled = !session.busy, onClick = studio::reconnect, colors = action) {
                                    Text(stringResource(R.string.reconnect))
                                }
                                "auth_revoked" -> TextButton(onClick = { preferences = true }, colors = action) {
                                    Text(stringResource(R.string.connection))
                                }
                                else -> Spacer(Modifier.height(40.dp))
                            }
                        }
                        if (status == "update_required") {
                            Notice(listOfNotNull(stringResource(R.string.update_required_detail), state.connection.message).joinToString("\n"), amber())
                        }
                        val rejected = state.lastCommandAck?.takeUnless { it.ok }
                        val problem = (session.error ?: state.lastError ?: rejected?.let { it.error ?: stringResource(R.string.command_declined) }
                            ?: thread?.lastError)?.takeUnless { it == studio.dismissedProblem }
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
                        if (thread == null || skin == null) {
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
            studio.commandFor("create")?.ack, { newChat = null }, studio::createThread)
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
private fun RecentRow(row: RemoteRecentSession, enabled: Boolean, onResume: () -> Unit) {
    val provider = row.providerKind
    Surface(onClick = onResume, enabled = enabled, modifier = Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.extraLarge,
        color = Color.Transparent) {
        Row(Modifier.padding(horizontal = 16.dp, vertical = 9.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Column(Modifier.weight(1f)) {
                Text(displayTitle(row.title), maxLines = 1, overflow = TextOverflow.Ellipsis,
                    color = MaterialTheme.colorScheme.onSurface.copy(alpha = if (enabled) 1f else .5f))
                Row(horizontalArrangement = Arrangement.spacedBy(5.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(provider?.label ?: row.provider, color = provider?.accent() ?: MaterialTheme.colorScheme.onSurfaceVariant,
                        style = MaterialTheme.typography.labelSmall, maxLines = 1)
                    val detail = listOfNotNull(row.cwd?.trimEnd('/')?.substringAfterLast('/')?.takeIf { it.isNotEmpty() },
                        remember(row.updatedAt) { relativeTime(row.updatedAt) }).joinToString(" · ")
                    if (detail.isNotEmpty()) Text("· $detail", style = MaterialTheme.typography.labelSmall, maxLines = 1,
                        overflow = TextOverflow.Ellipsis, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
            Icon(Icons.Default.History, stringResource(R.string.resume), Modifier.size(18.dp),
                tint = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = if (enabled) 1f else .4f))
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
            when (status) {
                "auth_revoked" -> Button(enabled = !session.busy, modifier = Modifier.fillMaxWidth(), onClick = {
                    onClose()
                    studio.logout()
                }) { Text(stringResource(R.string.pair_again)) }
                "disconnected", "error" -> Button(enabled = !session.busy, modifier = Modifier.fillMaxWidth(), onClick = {
                    onClose()
                    studio.reconnect()
                }) { Text(stringResource(R.string.reconnect)) }
                "update_required" -> Unit
                else -> OutlinedButton(modifier = Modifier.fillMaxWidth(), onClick = {
                    onClose()
                    studio.disconnect()
                }) { Text(stringResource(R.string.disconnect)) }
            }
        }
    }, confirmButton = { TextButton(onClick = onClose) { Text(stringResource(R.string.close)) } })
}

@Composable
private fun ConnectionPill(connection: ConnectionStatus) {
    Pill(connectionLabel(connection), when (connection.status) {
        "connected" -> Provider.Codex.accent()
        "auth_revoked", "error" -> MaterialTheme.colorScheme.error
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
