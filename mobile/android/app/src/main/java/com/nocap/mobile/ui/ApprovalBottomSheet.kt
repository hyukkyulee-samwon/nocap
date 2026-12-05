package com.nocap.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.DesktopMac
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull

private val standardDecisions = listOf("accept", "accept_session", "decline", "cancel")
private val PrettyInput = Json { prettyPrint = true }

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ApprovalBottomSheet(
    approvals: List<ApprovalRequest>, allowApprovals: Boolean, enabled: Boolean, onDismiss: () -> Unit,
    submitted: ApprovalRequest?, ack: CommandAckState?, skin: ProviderChatSkin? = null,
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
    val answers = remember(request.approvalId, request.revision) { mutableStateMapOf<String, List<String>>() }
    val offered = request.options.map { it.id }.ifEmpty { standardDecisions }
    // Without the approval permission the sheet is a preview: nothing here can be answered.
    val editable = enabled && allowApprovals
    val answered = request.questions.all { question -> answers[question.id].orEmpty().any { it.isNotBlank() } }
    fun resolve(decision: String) {
        val rejecting = decision in setOf("cancel", "decline")
        // The Mac expects exactly one entry per question, each with trimmed non-empty values.
        val values = if (rejecting || request.questions.isEmpty()) null
        else request.questions.associate { question -> question.id to answers[question.id].orEmpty().map { it.trim() }.filter { it.isNotEmpty() } }
        onResolve(request, decision, values)
    }

    val buttonShape = skin?.buttonShape ?: ButtonDefaults.shape
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = skin?.sheet ?: BottomSheetDefaults.ContainerColor, contentColor = skin?.ink ?: MaterialTheme.colorScheme.onSurface) {
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState())
            .padding(start = 20.dp, end = 20.dp, bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                // The asking provider's mark, so a request is never answered for the wrong agent.
                if (skin != null) ProviderEmblem(request.provider, size = 22.dp, dark = skin.dark)
                Pill(stringResource(R.string.approval_needed_for, request.provider.label), amber())
            }
            if (remaining.size > 1) {
                Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    remaining.forEachIndexed { index, approval ->
                        FilterChip(approval.approvalId == request.approvalId, { selected = approval.approvalId },
                            enabled = submitted == null || ack != null,
                            label = { Text(stringResource(R.string.approval_request_n, index + 1)) })
                    }
                }
            }
            // Claude sends only a tool name and its JSON input. The command or edit inside is what is being approved.
            val derived = remember(request.toolName, request.toolInput) { ToolCallRules.approvalView(request.toolName, request.toolInput) }
            Text(request.title, style = MaterialTheme.typography.headlineSmall, fontFamily = skin?.titleFont)
            (request.description ?: derived?.note)?.let { Text(it, color = MaterialTheme.colorScheme.onSurfaceVariant) }
            request.cwd?.let {
                Text(stringResource(R.string.workspace), style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
                CodeBlock(it)
            }
            (request.command ?: derived?.command)?.let { Terminal(it, null, "", skin) }
            (request.diff ?: derived?.diff)?.let { diff ->
                Surface(shape = skin?.cardShape ?: MaterialTheme.shapes.medium, color = skin?.card ?: MaterialTheme.colorScheme.surface,
                    border = BorderStroke(1.dp, skin?.cardBorder ?: MaterialTheme.colorScheme.outlineVariant)) {
                    Box(Modifier.padding(12.dp)) { DiffView(diff) }
                }
            }
            request.toolName?.takeIf { it != request.title }?.let { Text(it, style = MaterialTheme.typography.titleSmall) }
            // Raw input is the fallback: questions are asked below, and a derived view already says what the input does.
            request.toolInput?.takeIf { request.questions.isEmpty() && derived == null && it !is JsonNull }?.let { input ->
                FencedCode("json", remember(input) { PrettyInput.encodeToString(JsonElement.serializer(), input) }, skin)
            }

            for (question in request.questions) {
                if (question.header.isNotBlank()) Text(question.header, style = MaterialTheme.typography.titleSmall)
                Text(question.question)
                val chosen = answers[question.id].orEmpty()
                if (question.options.isNotEmpty()) {
                    if (question.multiSelect) Text(stringResource(R.string.approval_choose_many),
                        style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    // Closed options: the Mac rejects any other value, so there is no free-text field.
                    for (option in question.options) {
                        val on = option.label in chosen
                        val pick = if (question.multiSelect) Modifier.toggleable(on, enabled = editable, role = Role.Checkbox) {
                            answers[question.id] = if (it) chosen + option.label else chosen - option.label
                        } else Modifier.selectable(on, enabled = editable, role = Role.RadioButton) {
                            answers[question.id] = listOf(option.label)
                        }
                        Row(Modifier.fillMaxWidth().clip(MaterialTheme.shapes.medium).then(pick).padding(vertical = 4.dp),
                            verticalAlignment = Alignment.CenterVertically) {
                            if (question.multiSelect) Checkbox(on, null, enabled = editable) else RadioButton(on, null, enabled = editable)
                            Column(Modifier.padding(start = 10.dp).weight(1f)) {
                                Text(option.label)
                                option.description?.let {
                                    Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                                }
                            }
                        }
                    }
                } else {
                    OutlinedTextField(chosen.firstOrNull().orEmpty(), { answers[question.id] = listOf(it) }, Modifier.fillMaxWidth(),
                        readOnly = !editable, label = { Text(stringResource(R.string.approval_answer)) },
                        colors = if (skin == null) OutlinedTextFieldDefaults.colors() else OutlinedTextFieldDefaults.colors(
                            focusedBorderColor = skin.accent, focusedLabelColor = skin.accentInk, cursorColor = skin.accent),
                        visualTransformation = if (question.isSecret) PasswordVisualTransformation() else VisualTransformation.None,
                        keyboardOptions = KeyboardOptions(keyboardType = if (question.isSecret) KeyboardType.Password else KeyboardType.Text))
                }
            }

            HorizontalDivider(Modifier.padding(vertical = 2.dp))
            if (submitted?.approvalId == request.approvalId) {
                if (ack == null) Text(stringResource(R.string.waiting_for_mac), color = MaterialTheme.colorScheme.onSurfaceVariant)
                else if (!ack.ok) Text(errorText(ack.error ?: stringResource(R.string.approval_declined_by_mac)), color = MaterialTheme.colorScheme.error)
            }

            if (!allowApprovals) {
                Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.large, color = MaterialTheme.colorScheme.surfaceContainerHigh) {
                    Row(Modifier.padding(16.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        Icon(Icons.Default.DesktopMac, null, tint = amber())
                        Column {
                            Text(stringResource(R.string.approve_on_mac), style = MaterialTheme.typography.titleMedium)
                            Text(stringResource(R.string.approve_on_mac_detail), style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                    }
                }
            } else {
                // Emphasis and colour come from the decision id alone. The Mac's style hint is
                // ignored so a mislabelled option can never make the risky choice look safe.
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    if ("decline" in offered) OutlinedButton(onClick = { resolve("decline") }, enabled = enabled,
                        modifier = Modifier.weight(1f).heightIn(min = 52.dp), shape = buttonShape,
                        colors = ButtonDefaults.outlinedButtonColors(contentColor = MaterialTheme.colorScheme.error),
                        border = BorderStroke(1.dp, MaterialTheme.colorScheme.error.copy(alpha = if (enabled) .7f else .25f))) {
                        Text(stringResource(R.string.decline))
                    }
                    if ("accept" in offered) Button(onClick = { resolve("accept") }, enabled = enabled && answered,
                        modifier = Modifier.weight(1f).heightIn(min = 52.dp), shape = buttonShape) {
                        Text(stringResource(if (request.questions.isEmpty()) R.string.allow else R.string.submit_answer))
                    }
                }
                if ("accept_session" in offered) FilledTonalButton(onClick = { resolve("accept_session") }, enabled = enabled && answered,
                    modifier = Modifier.fillMaxWidth(), shape = buttonShape) { Text(stringResource(R.string.allow_session)) }
                // Decisions this build has no layout for still need a way to be chosen.
                for (option in request.options.filter { it.id !in standardDecisions }) {
                    OutlinedButton(onClick = { resolve(option.id) }, enabled = enabled && answered, modifier = Modifier.fillMaxWidth(),
                        shape = buttonShape, colors = ButtonDefaults.outlinedButtonColors(contentColor = skin?.ink ?: MaterialTheme.colorScheme.primary)) {
                        Text(option.label)
                    }
                }
                // "Cancel" on a sheet reads as "close", but this decision stops the agent's turn.
                if ("cancel" in offered) TextButton(onClick = { resolve("cancel") }, enabled = enabled,
                    modifier = Modifier.align(Alignment.CenterHorizontally),
                    colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.onSurfaceVariant)) {
                    Text(stringResource(R.string.stop_turn))
                }
            }
        }
    }
}

/** Every change in the thread's latest turn, or the turn diff when the harness provides one. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun DiffBottomSheet(diffs: List<Pair<String?, String>>, skin: ProviderChatSkin? = null, onDismiss: () -> Unit) {
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = skin?.sheet ?: BottomSheetDefaults.ContainerColor, contentColor = skin?.ink ?: MaterialTheme.colorScheme.onSurface) {
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(start = 20.dp, end = 20.dp, bottom = 24.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp)) {
            Text(stringResource(R.string.diff_sheet_title), style = MaterialTheme.typography.titleLarge, fontFamily = skin?.titleFont)
            if (diffs.isEmpty()) Text(stringResource(R.string.diff_empty), color = MaterialTheme.colorScheme.onSurfaceVariant)
            for ((title, diff) in diffs) DiffView(diff, title)
        }
    }
}
