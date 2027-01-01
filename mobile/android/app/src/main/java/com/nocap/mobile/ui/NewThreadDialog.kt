package com.nocap.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.nocap.mobile.R
import com.nocap.mobile.core.*

internal val providerSettingsSaver = Saver<ProviderSettings, String>(
    save = { WireJson.encodeToString<ProviderSettings>(it) },
    restore = { WireJson.decodeFromString<ProviderSettings>(it) },
)

/** Mac folders offered in the new-chat picker, newest first. */
internal object WorkspaceRules {
    private fun key(provider: String) = provider.trim().lowercase().let { if (it == "agy") "antigravity" else it }
    private fun clean(path: String?) = path?.trim()?.let { if (it.length > 1) it.trimEnd('/') else it }.orEmpty()

    fun pathKey(path: String) = GroupingText.nfc(clean(path))

    /** An app bundle or the filesystem root is never a folder someone means to chat in. */
    fun usable(path: String) = path.isNotBlank() && path != "/" && !path.contains(".app/Contents")

    fun name(path: String) = path.trimEnd('/').substringAfterLast('/').ifEmpty { path }

    /** `/Users/me/dev/app` reads as `~/dev/app`. */
    fun display(path: String): String {
        val parts = path.split('/')
        return if (parts.size >= 3 && parts[0].isEmpty() && parts[1] == "Users") (listOf("~") + parts.drop(3)).joinToString("/") else path
    }

    /**
     * The Mac's recent list supplies the preferred path spelling and fallback order. It only lists
     * each path once, so rank each provider's folders by its own latest session or live thread.
     */
    fun merge(recent: List<RecentWorkspace>, threads: List<HarnessThreadSummary>, sessions: List<RemoteRecentSession>): List<RecentWorkspace> {
        val folders = linkedMapOf<Pair<String, String>, RecentWorkspace>()
        val latest = mutableMapOf<Pair<String, String>, Long>()
        fun add(row: RecentWorkspace, updatedAt: String?) {
            if (!usable(clean(row.path))) return
            val id = pathKey(row.path) to key(row.provider)
            folders.getOrPut(id) { row.copy(provider = id.second, project = row.project.ifBlank { name(row.path) }) }
            latest[id] = maxOf(latest[id] ?: 0L, GroupingText.millis(updatedAt))
        }
        for (row in recent) add(row, null)
        val macOrder = folders.keys.toList()
        for (thread in threads) add(RecentWorkspace(thread.cwd.orEmpty(), "", thread.provider.name), thread.updatedAt)
        for (session in sessions) add(RecentWorkspace(session.cwd.orEmpty(), session.project.orEmpty(), session.provider), session.updatedAt)
        // A CLI switch can hide a session. Tie its undated folder with the next older one for the stable sort.
        for ((older, newer) in macOrder.asReversed().zipWithNext()) if (latest[newer] == 0L) latest[newer] = latest.getValue(older)
        return folders.entries.sortedByDescending { latest.getValue(it.key) }.map { it.value }
    }

    /** One row per folder, the chosen provider's folders ahead of the rest. */
    fun forProvider(workspaces: List<RecentWorkspace>, provider: Provider): List<RecentWorkspace> {
        val mine = key(provider.name)
        return (workspaces.filter { it.provider == mine } + workspaces.filter { it.provider != mine }).distinctBy { pathKey(it.path) }
    }

    fun matches(workspace: RecentWorkspace, query: String): Boolean {
        return GroupingText.matches(GroupingText.fold(query), workspace.project, workspace.path)
    }

    fun search(workspaces: List<RecentWorkspace>, query: String): List<RecentWorkspace> {
        val needle = GroupingText.fold(query)
        return workspaces.filter { GroupingText.matches(needle, it.project, it.path) }
    }
}

internal class CreateDialogState(attemptId: String?, opening: Boolean, ack: CommandAckState?, uncertain: Boolean = false) {
    val result = ack?.takeIf { it.commandId == attemptId }
    val editable = !opening && result?.ok != true
    val pendingId = attemptId.takeIf { result == null || uncertain }
    // A blank submitted folder is a choice too. The next list may contain the chat we just made.
    val suggestFolder = editable && pendingId == null

    // An unchanged ID helps only while the Mac still has the receipt. A restored form has no in-memory result.
    val needsConfirmation = editable && pendingId != null

    fun start(confirmed: Boolean, submit: (String?) -> Unit): Boolean {
        if (!editable || (needsConfirmation && !confirmed)) return false
        submit(pendingId)
        return true
    }

    fun folderRequired(cwd: String, worktree: Boolean) = worktree && cwd.isBlank()

    fun folder(current: String, chosen: Boolean, offered: List<RecentWorkspace>) =
        if (!chosen && suggestFolder) offered.firstOrNull()?.path.orEmpty() else current
}

private const val VISIBLE_WORKSPACES = 5

/**
 * [preferred] is the provider to preselect (a quick-start card); otherwise the
 * dialog opens on the #1 cook-order provider that is available on the Mac.
 * [workspaces] are recent Mac folders (see [WorkspaceRules.merge]); the newest one
 * for the chosen provider is preselected so a chat never starts in an accidental folder.
 * [initialCwd] is a project's folder, when the dialog was opened from that project.
 * [onCreate]'s last arguments request a Git worktree and identify an earlier attempt from this form.
 */
@Composable
internal fun NewThreadDialog(
    capabilities: List<ProviderCapabilities>, cookOrder: List<CookOrderProjection>, workspaces: List<RecentWorkspace>,
    preferred: Provider?, enabled: Boolean, ack: CommandAckState?, onDismiss: () -> Unit,
    onCreate: (Provider, String?, ProviderSettings, String?, Boolean, String?) -> String?,
    allowApprovals: Boolean = true, opening: Boolean = false, initialCwd: String? = null, queueError: String? = null,
    uncertain: Boolean = false, draft: NewChatDraft?, onLeave: (NewChatDraft) -> Unit,
    conflict: @Composable (NewChatDraft) -> Unit = {},
) {
    fun available(provider: Provider) = capabilities.find { it.provider == provider }?.available == true
    var provider by rememberSaveable {
        mutableStateOf(draft?.provider ?: preferred
            ?: cookOrder.sortedBy { it.rank }.firstOrNull { available(it.provider) }?.provider
            ?: capabilities.firstOrNull { it.available }?.provider
            ?: Provider.Codex)
    }
    var selectedSettings by rememberSaveable(provider, stateSaver = providerSettingsSaver) {
        mutableStateOf(draft?.settings?.takeIf { draft.provider == provider } ?: provider.defaultSettings())
    }
    val settings = SettingsRules.forApprovalScope(selectedSettings, allowApprovals)
    val offered = remember(workspaces, provider) { WorkspaceRules.forProvider(workspaces, provider) }
    // The folder follows the provider (and a late-arriving list) until the user picks or types one.
    var cwdChosen by rememberSaveable { mutableStateOf(draft?.cwdChosen ?: !initialCwd.isNullOrBlank()) }
    var cwd by rememberSaveable {
        mutableStateOf(draft?.cwd?.takeIf { cwdChosen } ?: initialCwd?.takeIf { it.isNotBlank() } ?: offered.firstOrNull()?.path.orEmpty())
    }
    var worktree by rememberSaveable { mutableStateOf(draft?.worktree == true) }
    var query by rememberSaveable { mutableStateOf("") }
    var prompt by rememberSaveable { mutableStateOf(draft?.prompt.orEmpty()) }
    var attemptId by rememberSaveable { mutableStateOf(draft?.attemptId) }
    DisposableEffect(Unit) {
        onDispose { onLeave(NewChatDraft(prompt, attemptId, provider, selectedSettings, cwd, cwdChosen, worktree)) }
    }
    var refusal by rememberSaveable { mutableStateOf<String?>(null) }
    val form = CreateDialogState(attemptId, opening, ack, uncertain)
    val message = if (form.result?.ok == false) form.result.error ?: stringResource(R.string.new_chat_declined) else refusal
    if (form.result?.ok == false && form.pendingId == null) SideEffect {
        refusal = message
        attemptId = null
    }
    LaunchedEffect(form.result) { if (form.result?.ok == true) onDismiss() }
    LaunchedEffect(offered, form.suggestFolder) { cwd = form.folder(cwd, cwdChosen, offered) }
    val capability = capabilities.find { it.provider == provider }
    val needsFolder = form.folderRequired(cwd, worktree)
    val canStart = enabled && form.editable && capability?.available == true && !needsFolder
    var confirmRetry by remember(attemptId, form.needsConfirmation) { mutableStateOf(false) }
    fun start(confirmed: Boolean) {
        if (!canStart) return
        confirmRetry = !form.start(confirmed) { prior ->
            val folder = cwd.trim().takeIf { it.isNotBlank() }
            onCreate(provider, folder, settings, prompt.takeIf { it.isNotBlank() }, worktree, prior)?.let {
                attemptId = it
                refusal = null
            }
        }
    }
    val first = cookOrder.minByOrNull { it.rank }?.provider
    val tokens = LocalInstrumentTokens.current
    val korean = LocalConfiguration.current.locales[0].language == "ko"
    AlertDialog(onDismissRequest = onDismiss, containerColor = tokens.background, title = {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            HardwareLed(tokens.signalOrange)
            Text(stringResource(R.string.new_chat), style = MaterialTheme.typography.titleLarge, color = tokens.ink)
        }
    }, text = {
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            InstrumentModule(padding = PaddingValues(8.dp), spacing = 6.dp) {
                InstrumentLabel(if (korean) "서비스" else "Provider", color = tokens.mutedInk)
                Row(Modifier.height(IntrinsicSize.Min), horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    for (option in Provider.entries) {
                        val chosen = option == provider
                        InstrumentKey(
                            onClick = { provider = option }, enabled = form.editable, selected = chosen,
                            modifier = Modifier.weight(1f).fillMaxHeight(), contentPadding = PaddingValues(3.dp),
                        ) {
                            Column(horizontalAlignment = Alignment.CenterHorizontally,
                                verticalArrangement = Arrangement.spacedBy(4.dp, Alignment.CenterVertically)) {
                                ProviderEmblem(option, size = 16.dp, dark = if (chosen && form.editable) !tokens.dark else tokens.dark)
                                InstrumentLabel(option.shortLabel())
                                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(3.dp)) {
                                    HardwareLed(tokens.signalOrange, lit = available(option), size = 6.dp)
                                    if (option == first) InstrumentLabel(if (korean) "추천" else "Next")
                                }
                            }
                        }
                    }
                }
            }
            UnavailableBanner(capability)
            InstrumentWell(padding = PaddingValues(8.dp), spacing = 8.dp) {
                OutlinedTextField(cwd, { cwd = it; cwdChosen = true }, Modifier.fillMaxWidth(),
                    enabled = form.editable, label = { Text(stringResource(if (worktree) R.string.workspace else R.string.workspace_path)) },
                    isError = needsFolder, singleLine = true)
                if (needsFolder) Text(stringResource(R.string.error_cwd_required), color = MaterialTheme.colorScheme.error)
                if (!worktree && form.suggestFolder && cwd.isNotBlank()) {
                    conflict(NewChatDraft(prompt, attemptId, provider, selectedSettings, cwd, true, false))
                }
                if (offered.isNotEmpty()) {
                    val searchable = offered.size > VISIBLE_WORKSPACES
                    if (searchable) {
                        OutlinedTextField(query, { query = it }, Modifier.fillMaxWidth(), singleLine = true, enabled = form.editable,
                            textStyle = MaterialTheme.typography.bodyMedium,
                            placeholder = { Text(if (korean) "폴더 검색…" else "Search folders…", style = MaterialTheme.typography.bodyMedium) })
                    }
                    val current = remember(cwd) { WorkspaceRules.pathKey(cwd) }
                    val shown = remember(offered, query, searchable) {
                        val rows = if (searchable && query.isNotBlank()) WorkspaceRules.search(offered, query) else offered.take(VISIBLE_WORKSPACES)
                        rows.map { it to WorkspaceRules.pathKey(it.path) }
                    }
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        for ((workspace, folderKey) in shown) {
                            val chosen = current == folderKey
                            Surface(onClick = { cwd = if (chosen) "" else workspace.path; cwdChosen = true }, enabled = form.editable,
                                modifier = Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.medium,
                                color = tokens.surface,
                                border = BorderStroke(if (chosen) 1.5.dp else 1.dp, if (chosen) tokens.signalOrange else tokens.border)) {
                                Column(Modifier.heightIn(min = 48.dp).padding(horizontal = 12.dp, vertical = 7.dp), verticalArrangement = Arrangement.Center) {
                                    Text(workspace.project, style = MaterialTheme.typography.labelLarge, maxLines = 1, overflow = TextOverflow.Ellipsis,
                                        fontWeight = if (chosen) FontWeight.SemiBold else FontWeight.Medium)
                                    Text(WorkspaceRules.display(workspace.path), style = MaterialTheme.typography.bodySmall, maxLines = 1,
                                        overflow = TextOverflow.StartEllipsis, color = MaterialTheme.colorScheme.onSurfaceVariant)
                                }
                            }
                        }
                    }
                }
            }
            // Isolation needs a folder to cut the worktree from, and a pairing that may start chats.
            if ((worktree || cwd.isNotBlank()) && (enabled || opening)) {
                Surface(checked = worktree, onCheckedChange = { worktree = it; if (it) cwdChosen = true }, enabled = form.editable, modifier = Modifier.fillMaxWidth(),
                    shape = MaterialTheme.shapes.medium, color = MaterialTheme.colorScheme.surface,
                    border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant)) {
                    Row(Modifier.padding(start = 12.dp, end = 8.dp, top = 8.dp, bottom = 8.dp), verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        HardwareLed(tokens.signalOrange, lit = worktree)
                        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                            InstrumentLabel(stringResource(R.string.worktree_toggle))
                            Text(stringResource(R.string.worktree_hint), style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                        // The row is the toggle; the switch only shows its state.
                        Switch(checked = worktree, onCheckedChange = null, enabled = form.editable)
                    }
                }
            }
            // Without approval scope the Mac runs Antigravity in plan mode only; say so before the chat starts.
            if (provider == Provider.Antigravity && !allowApprovals) {
                Surface(shape = MaterialTheme.shapes.small, color = MaterialTheme.colorScheme.secondaryContainer,
                    contentColor = MaterialTheme.colorScheme.onSecondaryContainer) {
                    Text(stringResource(R.string.plan_only_badge), Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
                        style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold)
                }
            }
            SettingsRibbon(settings, capability, form.editable && capability?.available == true, allowApprovals) { selectedSettings = it }
            OutlinedTextField(prompt, { prompt = it }, Modifier.fillMaxWidth(), label = { Text(stringResource(R.string.initial_prompt)) },
                enabled = form.editable, minLines = 2, maxLines = 5)
            if (attemptId != null && opening) {
                LinearProgressIndicator(Modifier.fillMaxWidth())
                Text(stringResource(R.string.opening_chat), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            if (message != null) {
                val reason = if (message == stringResource(R.string.vm_not_queued)) queueError ?: message else message
                Text(errorText(reason), color = MaterialTheme.colorScheme.error)
            }
        }
    }, confirmButton = {
        InstrumentKey(primary = true, enabled = canStart, onClick = { start(false) }) { Text(stringResource(R.string.create_chat)) }
    }, dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.cancel)) } })
    if (confirmRetry) {
        AlertDialog(onDismissRequest = { confirmRetry = false },
            title = { Text(if (korean) "대화 시작을 다시 시도할까요?" else "Try starting the chat again?") },
            text = {
                Text(when {
                    prompt.isBlank() -> if (korean) "Mac에 이미 새 대화가 만들어졌을 수 있어요. 다시 시도하면 대화가 하나 더 생길 수 있어요."
                        else "Your Mac may have started this chat already. Trying again could create a second chat."
                    korean -> "Mac에 이미 새 대화가 만들어졌을 수 있어요. 다시 시도하면 대화가 하나 더 생기고 첫 메시지가 두 번 전송될 수 있어요."
                    else -> "Your Mac may have started this chat already. Trying again could create a second chat and send the first message twice."
                })
            },
            confirmButton = {
                TextButton(enabled = canStart, onClick = { start(true) }) {
                    Text(if (korean) "그래도 다시 시도" else "Try again anyway")
                }
            },
            dismissButton = { TextButton(onClick = { confirmRetry = false }) { Text(stringResource(R.string.cancel)) } })
    }
}
