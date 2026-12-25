package com.nocap.mobile.ui

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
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
) {
    /**
     * Retrying launches the same preview again, which keeps the edits and lets the Mac recognise the repeat.
     * Only without a usable preview does it ask for a new one.
     */
    val retryLaunches: Boolean get() = preview != null && !previewStale

    companion object {
        fun isStalePreview(code: String?): Boolean = code in setOf("preview_expired", "preview_mismatch", "preview_required")
    }
}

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
    onRetry: () -> Unit, onDismiss: () -> Unit, onContinue: (RemoteRelayExecuteReq) -> Unit,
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
            val candidates = remember(preview) {
                preview.targetCandidates.ifEmpty { Provider.entries }.filter { it != preview.sourceProvider }
            }
            val saveKey = preview.previewId ?: "${preview.sourceProvider.name}:${preview.sourceLabel}"
            var targetName by rememberSaveable(saveKey) {
                mutableStateOf((preview.recommendedTarget.takeIf { it in candidates } ?: candidates.firstOrNull())?.name)
            }
            val target = Provider.entries.firstOrNull { it.name == targetName && it in candidates }
                ?: preview.recommendedTarget.takeIf { it in candidates }
                ?: candidates.firstOrNull()
            var includedList by rememberSaveable(saveKey) {
                mutableStateOf(ArrayList(preview.sections.filter { it.included }.map { it.id }))
            }
            val included = remember(includedList) { includedList.toSet() }
            // Keep the original suggestion intact so rechecking an excerpt restores its text.
            var editedPrompt by rememberSaveable(saveKey) { mutableStateOf<String?>(null) }
            val prompt = editedPrompt ?: remember(preview, included) {
                preview.sections.fold(preview.suggestedPrompt) { text, section ->
                    if (section.id in included || section.content.isBlank()) text else text.replace(section.content, "")
                }
            }
            val chosen = target
            Column(Modifier.weight(1f, fill = false).fillMaxWidth().verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Text("${preview.sourceProvider.relayName} · ${preview.sourceLabel}", style = MaterialTheme.typography.titleMedium)
                preview.cwd?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = skin.inkMuted) }
                Text(listOfNotNull(preview.gitBranch ?: preview.gitRevision?.take(10),
                    stringResource(R.string.diff_files, preview.changedFiles.size),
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
                            onClick = { targetName = provider.name }, label = { Text(provider.relayName) })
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
                            val nextSet = if (include) included + section.id else included - section.id
                            includedList = ArrayList(nextSet)
                            if (!include && section.content.isNotBlank()) editedPrompt = editedPrompt?.replace(section.content, "")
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
                OutlinedTextField(prompt, { editedPrompt = it }, Modifier.fillMaxWidth(), minLines = 3, maxLines = 8,
                    enabled = !state.executing, label = { Text(stringResource(R.string.relay_prompt)) })
            }
            val canLaunch = canWrite && chosen != null && !state.executing && (included.isNotEmpty() || prompt.isNotBlank())
            fun launch() {
                if (chosen != null) onContinue(RemoteRelayExecuteReq(
                    sourceThreadId = state.source.sourceThreadId, sourceProvider = preview.sourceProvider,
                    sourceSessionId = state.source.sourceSessionId, targetProvider = chosen, cwd = preview.cwd,
                    includedSectionIds = preview.sections.map { it.id }.filter { it in included },
                    customPrompt = prompt.trim().ifEmpty { null }, preserveRemoteShared = preview.preserveRemoteShared,
                    previewId = preview.previewId,
                ))
            }
            HorizontalDivider()
            state.error?.let { errMsg ->
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(errorText(errMsg), Modifier.weight(1f), style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error, maxLines = 3, overflow = TextOverflow.Ellipsis)
                    TextButton(onClick = { if (state.retryLaunches) launch() else onRetry() },
                        enabled = if (state.retryLaunches) canLaunch else canWrite && !state.executing) {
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
