package com.nocap.mobile.ui

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.*

private val standardDecisions = listOf(
    ApprovalOption("accept", "Allow", "primary"),
    ApprovalOption("accept_session", "Allow session", "secondary"),
    ApprovalOption("decline", "Decline", "danger"),
    ApprovalOption("cancel", "Cancel", "secondary"),
)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ApprovalBottomSheet(
    approvals: List<ApprovalRequest>, allowApprovals: Boolean, enabled: Boolean, onDismiss: () -> Unit,
    submitted: ApprovalRequest?, ack: CommandAckState?,
    onResolve: (ApprovalRequest, String, Map<String, List<String>>?) -> Unit,
) {
    val remaining = if (submitted != null && ack?.ok == true) approvals.filterNot { it.approvalId == submitted.approvalId } else approvals
    var selected by remember { mutableStateOf<String?>(null) }
    val request = remaining.find { it.approvalId == selected }
        ?: submitted?.takeUnless { ack?.ok == true } ?: remaining.firstOrNull()
    if (request == null) {
        LaunchedEffect(Unit) { onDismiss() }
        return
    }
    val answers = remember(request.approvalId, request.revision) { mutableStateMapOf<String, String>() }
    val choices = request.options.ifEmpty { standardDecisions }
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState())
            .padding(start = 20.dp, end = 20.dp, bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Pill("Needs approval · ${request.provider.label}", amber())
            if (!allowApprovals) Text("Tool approvals are read only for this pairing.")
            if (remaining.size > 1) {
                Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    remaining.forEachIndexed { index, approval ->
                        FilterChip(approval.approvalId == request.approvalId, { selected = approval.approvalId },
                            enabled = submitted == null || ack != null,
                            label = { Text("Request ${index + 1}") })
                    }
                }
            }
            Text(request.title, style = MaterialTheme.typography.headlineSmall)
            request.description?.let { Text(it) }
            request.cwd?.let {
                Text("Workspace", style = MaterialTheme.typography.labelMedium)
                CodeBlock(it)
            }
            request.command?.let { Terminal(it, null, "") }
            request.diff?.let { DiffText(it) }
            request.toolName?.let { Text(it, style = MaterialTheme.typography.titleSmall) }
            request.toolInput?.let { CodeBlock(it.toString()) }
            for (q in request.questions) {
                if (q.header.isNotBlank()) Text(q.header, style = MaterialTheme.typography.titleSmall)
                Text(q.question)
                for (option in q.options) {
                    FilterChip(selected = answers[q.id] == option.label, onClick = { answers[q.id] = option.label },
                        enabled = enabled,
                        label = { Text(listOfNotNull(option.label, option.description).joinToString(" · ")) })
                }
                OutlinedTextField(answers[q.id].orEmpty(), { answers[q.id] = it }, Modifier.fillMaxWidth(),
                    readOnly = !enabled,
                    label = { Text("Answer") }, visualTransformation = if (q.isSecret) PasswordVisualTransformation() else VisualTransformation.None,
                    keyboardOptions = KeyboardOptions(keyboardType = if (q.isSecret) KeyboardType.Password else KeyboardType.Text))
            }
            HorizontalDivider()
            if (submitted?.approvalId == request.approvalId) {
                if (ack == null) Text("Waiting for the Mac…")
                else if (!ack.ok) Text(ack.error ?: "The Mac declined the resolution.", color = MaterialTheme.colorScheme.error)
            }
            for (option in choices) {
                val rejecting = option.id in setOf("cancel", "decline")
                val canResolve = enabled && (rejecting || request.questions.all { !answers[it.id].isNullOrBlank() })
                val action = {
                    val values = if (rejecting || answers.isEmpty()) null else answers.mapValues { listOf(it.value) }
                    onResolve(request, option.id, values)
                }
                val label = standardDecisions.find { it.id == option.id }?.label ?: option.label
                if (option.style == "primary") {
                    Button(onClick = action, enabled = canResolve, modifier = Modifier.fillMaxWidth()) { Text(label) }
                } else OutlinedButton(onClick = action, enabled = canResolve, modifier = Modifier.fillMaxWidth()) {
                    Text(label, color = if (option.style == "danger" && canResolve) MaterialTheme.colorScheme.error else LocalContentColor.current)
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun DiffBottomSheet(diff: String?, onDismiss: () -> Unit) {
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(20.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("Thread diff", style = MaterialTheme.typography.headlineSmall)
            if (diff.isNullOrBlank()) Text("No diff in this thread yet.")
            else Box(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState())) { DiffText(diff) }
        }
    }
}
