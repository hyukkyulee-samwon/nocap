package com.nocap.mobile.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.*
import kotlin.math.ceil
import kotlin.math.roundToInt
import kotlinx.coroutines.launch

@Composable
fun MainStudioScreen(state: MobileUiState, session: SessionUi, studio: NocapViewModel) {
    val drawer = rememberDrawerState(DrawerValue.Closed)
    val scope = rememberCoroutineScope()
    val drafts = rememberSaveableStateHolder()
    val online = state.connection.status == "connected"
    val canWrite = online && session.allowWrite && !studio.commandPending
    val canApprove = online && session.allowApprovals && !studio.commandPending
    val snapshot = state.activeSnapshot?.takeIf { it.thread.threadId == state.selectedThreadId }
    val thread = state.threads.find { it.threadId == state.selectedThreadId } ?: snapshot?.thread
    val capability = state.capabilities.find { it.provider == thread?.provider }
    var newChat by rememberSaveable { mutableStateOf(false) }
    var preferences by rememberSaveable { mutableStateOf(false) }
    var showDiff by rememberSaveable(thread?.threadId) { mutableStateOf(false) }
    var reviewThread by rememberSaveable { mutableStateOf<String?>(null) }
    val approvals = snapshot?.pendingApprovals.orEmpty()
    val closeDrawer: () -> Unit = { scope.launch { drawer.close() } }
    BackHandler(enabled = drawer.isOpen, onBack = closeDrawer)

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
                    newChat = true
                }, enabled = canWrite,
                    modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp)) {
                    Icon(Icons.Default.Add, null)
                    Text("New chat")
                }
                Text("Threads", Modifier.padding(8.dp), style = MaterialTheme.typography.labelLarge)
                // The Rust snapshot already pins approval and running threads.
                LazyColumn(Modifier.weight(1f)) {
                    items(state.threads, key = { it.threadId }) { row ->
                        NavigationDrawerItem(selected = row.threadId == thread?.threadId, label = {
                            Column(Modifier.padding(vertical = 5.dp)) {
                                Text(row.title, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                Text(row.provider.label, color = row.provider.accent(), style = MaterialTheme.typography.labelSmall)
                            }
                        }, badge = {
                            when {
                                row.pendingApprovalCount > 0uL || row.status == "needs_approval" -> Pill("Needs approval", amber())
                                row.status == "running" -> Pill("Live streaming", Provider.Codex.accent(), dot = true)
                                row.status == "stopping" -> Text("Stopping", style = MaterialTheme.typography.labelSmall)
                            }
                        }, onClick = {
                            reviewThread = null
                            studio.selectThread(row.threadId)
                            closeDrawer()
                        })
                    }
                }
                HorizontalDivider()
                Row {
                    TextButton(onClick = {
                        closeDrawer()
                        preferences = true
                    }) { Text("Settings") }
                    TextButton(enabled = !session.busy, onClick = studio::logout) { Text("Log out") }
                }
            }
        }
    }) {
        Column(Modifier.fillMaxSize()) {
            Row(Modifier.fillMaxWidth().padding(end = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = { scope.launch { drawer.open() } }) { Icon(Icons.Default.Menu, "Open threads") }
                Column(Modifier.weight(1f).padding(vertical = 8.dp)) {
                    Text(thread?.title ?: "Studio", style = MaterialTheme.typography.titleMedium,
                        maxLines = 1, overflow = TextOverflow.Ellipsis)
                    thread?.let { Text(it.provider.label, color = it.provider.accent(), style = MaterialTheme.typography.labelSmall) }
                }
                if (!session.allowWrite) Pill(if (session.allowApprovals) "Approvals only" else "Read only", amber())
                if (thread?.provider == Provider.Codex) TextButton(onClick = { showDiff = true }) { Text("Diff") }
            }
            QuotaStrip(state.cookOrder)
            HorizontalDivider()
            if (!online) Row(Modifier.fillMaxWidth().padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                ConnectionPill(state.connection)
                if (state.connection.status in setOf("disconnected", "auth_revoked", "error")) {
                    TextButton(onClick = { preferences = true }) { Text("Connection settings") }
                }
            }
            val rejected = state.lastCommandAck?.takeUnless { it.ok }
            val problem = session.error ?: state.lastError ?: rejected?.let { it.error ?: "The Mac declined the command." }
                ?: thread?.lastError
            if (problem != null) {
                Surface(Modifier.fillMaxWidth(), color = MaterialTheme.colorScheme.errorContainer) {
                    Row(Modifier.padding(horizontal = 12.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                        Text(problem, Modifier.weight(1f), style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onErrorContainer)
                        if (session.error != null) TextButton(onClick = studio::clearError) { Text("Dismiss") }
                    }
                }
            }
            val waiting = state.threads.firstOrNull { it.pendingApprovalCount > 0uL && it.threadId != thread?.threadId }
            if (approvals.isEmpty() && waiting != null) {
                Surface(onClick = {
                    reviewThread = waiting.threadId
                    studio.selectThread(waiting.threadId)
                }, modifier = Modifier.fillMaxWidth(), color = amber().copy(alpha = .16f), contentColor = amber()) {
                    Text("Needs approval · ${waiting.title}  ›", Modifier.padding(12.dp),
                        maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.labelLarge)
                }
            }
            if (thread == null) {
                Column(Modifier.weight(1f).fillMaxWidth(), verticalArrangement = Arrangement.Center,
                    horizontalAlignment = Alignment.CenterHorizontally) {
                    Text(if (!online) "Connect to load threads" else if (state.threads.isEmpty()) "No threads yet" else "Select a thread",
                        style = MaterialTheme.typography.titleMedium)
                    TextButton(onClick = { newChat = true }, enabled = canWrite) { Text("New chat") }
                }
            } else {
                key(thread.threadId) { ChatCanvas(snapshot, thread.provider, Modifier.weight(1f)) }
                if (approvals.isNotEmpty()) {
                    Surface(onClick = { reviewThread = thread.threadId }, modifier = Modifier.fillMaxWidth(),
                        color = amber().copy(alpha = .16f), contentColor = amber()) {
                        Text("Review pending approvals (${approvals.size})  ›", Modifier.padding(12.dp),
                            style = MaterialTheme.typography.labelLarge)
                    }
                }
                UnavailableBanner(capability)
                val liveSettings = capability?.supportsLiveSettings == true
                drafts.SaveableStateProvider(thread.threadId) {
                    var nextTurnSettings by rememberSaveable(thread.settings, stateSaver = providerSettingsSaver) { mutableStateOf(thread.settings) }
                    SettingsRibbon(if (liveSettings) thread.settings else nextTurnSettings, capability,
                        canWrite && capability?.available == true && (liveSettings || thread.status in setOf("idle", "error")), snapshot?.rateLimit) {
                        if (liveSettings) studio.updateSettings(thread.threadId, it) else nextTurnSettings = it
                    }
                    Composer(thread, capability, canWrite, if (liveSettings) null else nextTurnSettings, studio)
                }
            }
        }
    }

    if (showDiff) {
        val lastChange = snapshot?.items?.lastOrNull { it.diff != null || it.kind == "diff" }
        DiffBottomSheet(snapshot?.latestDiff ?: lastChange?.diff ?: lastChange?.text) { showDiff = false }
    }
    if (reviewThread != null && reviewThread == thread?.threadId && snapshot != null) {
        ApprovalBottomSheet(approvals, session.allowApprovals, canApprove, onDismiss = {
            reviewThread = null
            studio.closeApproval()
        }, submitted = studio.submittedApproval?.takeIf { it.threadId == reviewThread },
            ack = studio.commandFor("approval")?.ack, onResolve = studio::resolveApproval)
    }
    if (newChat) NewThreadDialog(state.capabilities, canWrite, studio.commandFor("create")?.ack, { newChat = false }, studio::createThread)
    if (preferences) {
        val reconnect = state.connection.status in setOf("disconnected", "error")
        AlertDialog(onDismissRequest = { preferences = false }, title = { Text("Connection settings") }, text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                ConnectionPill(state.connection)
                state.endpoint?.let { Text(it) }
                if (state.connection.status == "auth_revoked") Text("Log out and pair again with a new invite from your Mac.")
            }
        }, confirmButton = {
            TextButton(enabled = !session.busy, onClick = {
                preferences = false
                when {
                    state.connection.status == "auth_revoked" -> studio.logout()
                    reconnect -> studio.reconnect()
                    else -> studio.disconnect()
                }
            }) { Text(if (state.connection.status == "auth_revoked") "Log out" else if (reconnect) "Reconnect" else "Disconnect") }
        }, dismissButton = { TextButton(onClick = { preferences = false }) { Text("Close") } })
    }
}

@Composable
private fun ConnectionPill(connection: ConnectionStatus) {
    val label = when (connection.status) {
        "reconnecting" -> "Retry ${connection.attempt} · ${ceil((connection.retryInMs ?: 0uL).toDouble() / 1000).toInt()}s"
        "auth_revoked" -> "Access revoked"
        else -> connection.status.replaceFirstChar { it.uppercase() }
    }
    Pill(label, if (connection.status == "connected") Provider.Codex.accent() else amber(), dot = true)
}

private fun percent(value: Double?) = value?.let { "${it.roundToInt()}%" } ?: "—"

@Composable
private fun QuotaStrip(order: List<CookOrderProjection>) {
    if (order.isEmpty()) return
    Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = 12.dp, vertical = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        for (quota in order.sortedBy { it.rank }) {
            val color = when (quota.urgency) {
                "critical" -> MaterialTheme.colorScheme.error
                "high" -> amber()
                "medium" -> quota.provider.accent()
                else -> MaterialTheme.colorScheme.onSurfaceVariant
            }
            Surface(shape = MaterialTheme.shapes.medium, color = color.copy(alpha = .1f)) {
                Column(Modifier.padding(horizontal = 9.dp, vertical = 5.dp)) {
                    Text("#${quota.rank}  ${quota.provider.label} · ${quota.label}", color = color,
                        style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.Bold)
                    Text("5h ${percent(quota.sessionRemaining)}   Week ${percent(quota.weeklyRemaining)}",
                        style = MaterialTheme.typography.labelSmall)
                }
            }
        }
    }
}
