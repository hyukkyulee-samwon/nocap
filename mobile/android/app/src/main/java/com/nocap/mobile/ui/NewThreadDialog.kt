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
     * The Mac's own recent list leads; folders of live threads and archived sessions follow, newest
     * first. One entry per folder and provider, so each provider can find its own newest folder.
     */
    fun merge(recent: List<RecentWorkspace>, threads: List<HarnessThreadSummary>, sessions: List<RemoteRecentSession>): List<RecentWorkspace> {
        val all = recent.map { it.copy(provider = key(it.provider)) } +
            threads.sortedByDescending { it.updatedAt }.map { RecentWorkspace(it.cwd.orEmpty(), "", key(it.provider.name)) } +
            sessions.sortedByDescending { it.updatedAt.orEmpty() }.map { RecentWorkspace(it.cwd.orEmpty(), it.project.orEmpty(), key(it.provider)) }
        // Most rows repeat a folder verbatim; dropping those first leaves few paths to normalize.
        return all.distinctBy { it.path to it.provider }
            .filter { usable(clean(it.path)) }.distinctBy { pathKey(it.path) to it.provider }
            .map { if (it.project.isBlank()) it.copy(project = name(it.path)) else it }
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

internal class CreateDialogState(attemptId: String?, opening: Boolean, ack: CommandAckState?) {
    val result = ack?.takeIf { it.commandId == attemptId }
    val editable = !opening && result?.ok != true
}

private const val VISIBLE_WORKSPACES = 5

/**
 * [preferred] is the provider to preselect (a quick-start card); otherwise the
 * dialog opens on the #1 cook-order provider that is available on the Mac.
 * [workspaces] are recent Mac folders (see [WorkspaceRules.merge]); the newest one
 * for the chosen provider is preselected so a chat never starts in an accidental folder.
 * [initialCwd] is a project's folder, when the dialog was opened from that project.
 * [onCreate]'s last argument asks for the chat to run in its own Git worktree of the folder.
 */
@Composable
internal fun NewThreadDialog(
    capabilities: List<ProviderCapabilities>, cookOrder: List<CookOrderProjection>, workspaces: List<RecentWorkspace>,
    preferred: Provider?, enabled: Boolean, ack: CommandAckState?, onDismiss: () -> Unit,
    onCreate: (Provider, String?, ProviderSettings, String?, Boolean) -> String?,
    allowApprovals: Boolean = true, opening: Boolean = false, initialCwd: String? = null, queueError: String? = null,
) {
    fun available(provider: Provider) = capabilities.find { it.provider == provider }?.available == true
    var provider by rememberSaveable {
        mutableStateOf(preferred
            ?: cookOrder.sortedBy { it.rank }.firstOrNull { available(it.provider) }?.provider
            ?: capabilities.firstOrNull { it.available }?.provider
            ?: Provider.Codex)
    }
    var selectedSettings by rememberSaveable(provider, stateSaver = providerSettingsSaver) { mutableStateOf(provider.defaultSettings()) }
    val settings = SettingsRules.forApprovalScope(selectedSettings, allowApprovals)
    val offered = remember(workspaces, provider) { WorkspaceRules.forProvider(workspaces, provider) }
    // The folder follows the provider (and a late-arriving list) until the user picks or types one.
    var cwdChosen by rememberSaveable { mutableStateOf(!initialCwd.isNullOrBlank()) }
    var cwd by rememberSaveable { mutableStateOf(initialCwd?.takeIf { it.isNotBlank() } ?: offered.firstOrNull()?.path.orEmpty()) }
    var worktree by rememberSaveable { mutableStateOf(false) }
    var query by rememberSaveable { mutableStateOf("") }
    var prompt by rememberSaveable { mutableStateOf("") }
    var attemptId by rememberSaveable { mutableStateOf<String?>(null) }
    val form = CreateDialogState(attemptId, opening, ack)
    LaunchedEffect(form.result) { if (form.result?.ok == true) onDismiss() }
    LaunchedEffect(offered, form.editable) { if (!cwdChosen && form.editable) cwd = offered.firstOrNull()?.path.orEmpty() }
    val capability = capabilities.find { it.provider == provider }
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
                    enabled = form.editable, label = { Text(stringResource(R.string.workspace_path)) }, singleLine = true)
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
            if (cwd.isNotBlank() && (enabled || opening)) {
                Surface(checked = worktree, onCheckedChange = { worktree = it }, enabled = form.editable, modifier = Modifier.fillMaxWidth(),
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
            if (form.result?.ok == false) {
                val message = form.result.error
                val reason = if (message == stringResource(R.string.vm_not_queued)) queueError ?: message else message
                Text(errorText(reason ?: stringResource(R.string.new_chat_declined)), color = MaterialTheme.colorScheme.error)
            }
        }
    }, confirmButton = {
        InstrumentKey(primary = true, enabled = enabled && form.editable && capability?.available == true, onClick = {
            val folder = cwd.takeIf { it.isNotBlank() }
            onCreate(provider, folder, settings, prompt.takeIf { it.isNotBlank() }, worktree && folder != null)?.let { attemptId = it }
        }) { Text(stringResource(R.string.create_chat)) }
    }, dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.cancel)) } })
}
