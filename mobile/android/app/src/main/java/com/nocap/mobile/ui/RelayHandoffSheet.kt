package com.nocap.mobile.ui

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.nocap.mobile.R
import com.nocap.mobile.core.*

internal data class RelayHandoffState(
    val source: RemoteRelayPreviewReq,
    val preview: RemoteRelayPreview? = null,
    val executing: Boolean = false,
    val error: String? = null,
    val completed: Boolean = false,
    val message: String? = null,
    /** A launch from this preview got no answer, so the handoff may already exist on the Mac. */
    val unconfirmed: Boolean = false,
    /** The Mac will not launch this preview any more. */
    val previewStale: Boolean = false,
    val draft: RelayDraft? = null,
) {
    /** Retry can use the same preview until the Mac reports it stale. */
    val canLaunchPreview: Boolean get() = preview != null && !previewStale && !executing && !completed

    // Keep the editor in the ViewModel while the replacement preview is loading (including failed retries).
    fun loadingPreview() = RelayHandoffState(source, draft = draft)

    fun withPreview(next: RemoteRelayPreview): RelayHandoffState {
        val candidates = next.targets()
        val target = draft?.target?.takeIf { it in candidates }
            ?: next.recommendedTarget.takeIf { it in candidates } ?: candidates.firstOrNull()
        val included = next.sections.filter { section ->
            if (draft != null && section.id in draft.sectionIds) section.id in draft.included else section.included
        }.map { it.id }.toSet()
        return copy(preview = next, draft = RelayDraft(draft?.prompt ?: next.suggestedPrompt, included, target,
            next.sections.map { it.id }.toSet()))
    }

    fun launchRequest(shown: RemoteRelayPreview): RemoteRelayExecuteReq? {
        if (!canLaunchPreview || preview != shown) return null
        val (prompt, included, target) = draft ?: return null
        if (target == null || target !in shown.targets() || (included.isEmpty() && prompt.isBlank())) return null
        return shown.handoffRequest(source, target, included, prompt)
    }

    companion object {
        fun isStalePreview(code: String?): Boolean = code in setOf("preview_expired", "preview_mismatch", "preview_required")
    }
}

/** The Mac appends selected sections separately from the editable prompt. */
internal data class RelayDraft(
    val prompt: String, val included: Set<String>, val target: Provider? = null, val sectionIds: Set<String> = included,
) {
    fun withSection(id: String, include: Boolean) = copy(included = if (include) included + id else included - id)
}

private fun RemoteRelayPreview.targets() = targetCandidates.ifEmpty { Provider.entries }.filter { it != sourceProvider }

internal fun RemoteRelayPreview.handoffRequest(
    source: RemoteRelayPreviewReq, target: Provider, included: Set<String>, prompt: String,
) = RemoteRelayExecuteReq(
    sourceThreadId = source.sourceThreadId, sourceProvider = sourceProvider,
    sourceSessionId = source.sourceSessionId, targetProvider = target, cwd = cwd,
    includedSectionIds = sections.map { it.id }.filter { it in included },
    customPrompt = prompt, preserveRemoteShared = preserveRemoteShared, previewId = previewId,
)

private val Provider.relayName get() = if (this == Provider.Claude) "Claude" else label

@Composable
private fun RemoteRelaySection.localizedTitle(): String = when (id) {
    "objective" -> stringResource(R.string.relay_objective)
    "plan" -> stringResource(R.string.plan)
    "diff" -> stringResource(R.string.diff)
    "checks" -> stringResource(R.string.relay_checks)
    "excerpts" -> stringResource(R.string.relay_excerpts)
    else -> title
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun RelayHandoffSheet(
    state: RelayHandoffState, skin: ProviderChatSkin, canWrite: Boolean,
    onRetry: () -> Unit, onDismiss: () -> Unit, onContinue: (RemoteRelayPreview) -> Unit,
    onEdit: ((RelayDraft) -> RelayDraft) -> Unit,
) {
    val executing by rememberUpdatedState(state.executing)
    val sheet = rememberModalBottomSheetState(skipPartiallyExpanded = true,
        confirmValueChange = { it != SheetValue.Hidden || !executing })
    ModalBottomSheet(onDismissRequest = { if (!state.executing) onDismiss() }, sheetState = sheet,
        containerColor = skin.sheet, contentColor = skin.ink) {
        Column(Modifier.fillMaxWidth().navigationBarsPadding().imePadding().padding(horizontal = 16.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(stringResource(R.string.relay_title), style = MaterialTheme.typography.titleLarge, fontFamily = skin.titleFont)
            val preview = state.preview
            if (state.completed) {
                Text(state.message ?: stringResource(R.string.relay_complete))
                Button(onClick = onDismiss, modifier = Modifier.fillMaxWidth()) { Text(stringResource(R.string.done)) }
                return@Column
            }
            if (preview == null) {
                if (state.error == null) LinearProgressIndicator(Modifier.fillMaxWidth())
                else {
                    Text(errorText(state.error), color = MaterialTheme.colorScheme.error)
                    OutlinedButton(onClick = onRetry, enabled = canWrite) { Text(stringResource(R.string.relay_retry)) }
                }
                return@Column
            }
            val candidates = remember(preview) { preview.targets() }
            val draft = state.draft ?: return@Column
            val (prompt, included, chosen) = draft
            Column(Modifier.weight(1f, fill = false).fillMaxWidth().verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Text("${preview.sourceProvider.relayName} · ${preview.sourceLabel}", style = MaterialTheme.typography.titleMedium)
                preview.cwd?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = skin.inkMuted) }
                Text(listOfNotNull(preview.gitBranch ?: preview.gitRevision?.take(10),
                    pluralStringResource(R.plurals.diff_files, preview.changedFiles.size, preview.changedFiles.size),
                    stringResource(R.string.relay_redactions, preview.totalRedactions)).joinToString(" · "),
                    style = MaterialTheme.typography.labelMedium, color = skin.inkMuted)
                if (preview.changedFiles.isNotEmpty()) {
                    var allFiles by remember(preview) { mutableStateOf(false) }
                    val changedFiles = remember(preview) { preview.changedFiles.joinToString("\n") }
                    Text(changedFiles, style = MaterialTheme.typography.bodySmall,
                        maxLines = if (allFiles) Int.MAX_VALUE else 3, overflow = TextOverflow.Ellipsis)
                    if (preview.changedFiles.size > 3) TextButton(onClick = { allFiles = !allFiles }) {
                        Text(stringResource(if (allFiles) R.string.diff_fold_less else R.string.relay_all_files))
                    }
                }
                Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    Provider.entries.forEach { provider ->
                        FilterChip(selected = chosen == provider, enabled = provider in candidates && !state.executing,
                            onClick = { onEdit { it.copy(target = provider) } }, label = { Text(provider.relayName) })
                    }
                }
                if (chosen == preview.recommendedTarget && preview.reason.isNotBlank()) {
                    Text(preview.reason, style = MaterialTheme.typography.bodySmall, color = skin.inkMuted)
                }
                HorizontalDivider()
                for (section in preview.sections) key(section.id) {
                    val checked = section.id in included
                    var expanded by remember { mutableStateOf(false) }
                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                        Row(Modifier.weight(1f).heightIn(min = 48.dp).toggleable(checked, role = Role.Checkbox,
                            enabled = !state.executing) { include ->
                            onEdit { it.withSection(section.id, include) }
                        }, verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                            Checkbox(checked, null, enabled = !state.executing)
                            Text(section.localizedTitle(), style = MaterialTheme.typography.bodyMedium)
                        }
                        if (section.content.isNotBlank()) TextButton(onClick = { expanded = !expanded }) {
                            Text(stringResource(if (expanded) R.string.diff_fold_less else R.string.relay_review))
                        }
                    }
                    if (expanded) {
                        if (section.kind == "diff" || section.id == "diff") DiffView(section.content)
                        else CodeBlock(section.content, wrap = true)
                    }
                }
                OutlinedTextField(prompt, { text -> onEdit { it.copy(prompt = text) } }, Modifier.fillMaxWidth(), minLines = 3, maxLines = 8,
                    enabled = !state.executing, label = { Text(stringResource(R.string.relay_prompt)) })
            }
            val canLaunch = canWrite && chosen != null && state.canLaunchPreview && (included.isNotEmpty() || prompt.isNotBlank())
            fun launch() = onContinue(preview)
            HorizontalDivider()
            state.error?.let { errMsg ->
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(errorText(errMsg), Modifier.weight(1f), style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error, maxLines = 3, overflow = TextOverflow.Ellipsis)
                    TextButton(onClick = { if (state.previewStale) onRetry() else launch() },
                        enabled = if (state.previewStale) canWrite && !state.executing else canLaunch) {
                        Text(stringResource(R.string.relay_retry))
                    }
                }
            }
            Button(onClick = ::launch, enabled = canLaunch,
                modifier = Modifier.fillMaxWidth().heightIn(min = 52.dp), shape = skin.buttonShape) {
                if (state.executing) CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                else Text(if (chosen == null) stringResource(R.string.relay_no_target)
                    else stringResource(R.string.relay_continue, chosen.relayName))
            }
        }
    }
}
