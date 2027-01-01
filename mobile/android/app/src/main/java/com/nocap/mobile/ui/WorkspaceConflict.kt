package com.nocap.mobile.ui

import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.*

internal data class WorkspaceTarget(val thread: HarnessThreadSummary? = null, val session: RemoteRecentSession? = null) {
    fun title(privacy: Boolean): String {
        val provider = thread?.provider?.label ?: session?.providerKind?.label.orEmpty()
        return if (privacy) provider else (thread?.title ?: session?.title).orEmpty().ifBlank { provider }
    }
}

// Only use checkout identities reported by the Mac. Guessing from a common parent
// folder would treat separate worktrees (including nested ones) as a collision.
internal fun workspaceConflicts(
    threads: List<HarnessThreadSummary>, recents: List<RemoteRecentSession>, cwd: String?,
    current: HarnessThreadSummary? = null, preview: RemoteRecentSession? = null,
): List<WorkspaceTarget> {
    fun key(path: String?) = WorkspaceRules.pathKey(path.orEmpty()).takeIf {
        it.startsWith('/') && WorkspaceRules.usable(it) && ".." !in it.split('/')
    }
    val folder = key(cwd) ?: return emptyList()
    // An archived session or older summary may lack a root, but a peer with
    // the exact same cwd can identify it. Conflicting reports are ambiguous.
    val roots = mutableMapOf<String, String?>()
    for (thread in threads) {
        val checkout = key(thread.checkoutRoot) ?: continue
        val dir = key(thread.cwd) ?: continue
        roots[dir] = if (dir in roots && roots[dir] != checkout) null else checkout
    }
    val root = key(current?.checkoutRoot) ?: roots[folder] ?: folder
    fun sameFiles(path: String?, checkout: String? = null): Boolean {
        val dir = key(path) ?: return false
        return folder == dir || root == (key(checkout) ?: roots[dir] ?: dir)
    }
    val seen = mutableSetOf<Pair<Provider, String>>()
    fun seen(provider: Provider, id: String?) = !id.isNullOrBlank() && (provider to id) in seen
    fun remember(provider: Provider, id: String?) {
        if (!id.isNullOrBlank()) seen.add(provider to id)
    }
    current?.let { remember(it.provider, it.nativeResumeId); remember(it.provider, it.threadId) }
    preview?.providerKind?.let { remember(it, preview.id); remember(it, preview.resumeId) }
    val active = InboxRules.macActiveThreads(threads, recents)
    return buildList {
        for (t in threads) {
            if (!isRunningStatus(t.status) && t.status != "stopping" && t.activeTurnId == null &&
                t.pendingApprovalCount == 0uL && t.threadId !in active) continue
            if (seen(t.provider, t.threadId) || seen(t.provider, t.nativeResumeId) || !sameFiles(t.cwd, t.checkoutRoot)) continue
            remember(t.provider, t.threadId)
            remember(t.provider, t.nativeResumeId)
            add(WorkspaceTarget(thread = t))
        }
        for (r in recents) {
            val provider = r.providerKind ?: continue
            if (!r.isActive || seen(provider, r.id) || seen(provider, r.resumeId) || !sameFiles(r.cwd)) continue
            remember(provider, r.id)
            remember(provider, r.resumeId)
            add(WorkspaceTarget(session = r))
        }
    }
}

@Composable
internal fun WorkspaceConflictNotice(
    state: MobileUiState, cwd: String?, privacy: Boolean, current: HarnessThreadSummary? = null,
    preview: RemoteRecentSession? = null, onOpen: (WorkspaceTarget) -> Unit,
) {
    if (state.connection.status != "connected") return
    val recent = if (InboxRules.macActivityConfirmed(state)) state.recentSessions else emptyList()
    val matches = remember(state.threads, recent, cwd, current, preview) {
        workspaceConflicts(state.threads, recent, cwd, current, preview)
    }
    if (matches.isEmpty()) return
    var expanded by remember(cwd, current?.threadId, preview?.id) { mutableStateOf(false) }
    Box {
        Surface(onClick = { if (matches.size == 1) onOpen(matches.first()) else expanded = true },
            modifier = Modifier.fillMaxWidth(), color = amber().copy(alpha = .12f), contentColor = amber()) {
            Row(Modifier.heightIn(min = 48.dp).padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                val label = tr("같은 작업 폴더에서 진행 중", "Working in this checkout")
                val target = if (matches.size == 1) matches.first().title(privacy) else tr("세션 ${matches.size}개", "${matches.size} sessions")
                Text("$label · $target", Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.labelLarge)
                Text("  ›")
            }
        }
        DropdownMenu(expanded = expanded, onDismissRequest = { expanded = false }) {
            matches.forEachIndexed { index, target ->
                DropdownMenuItem(text = { Text("${index + 1}. ${target.title(privacy)}", maxLines = 1, overflow = TextOverflow.Ellipsis) },
                    onClick = { expanded = false; onOpen(target) })
            }
        }
    }
}
