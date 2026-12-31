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
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull

private val standardDecisions = listOf("accept", "accept_session", "decline", "cancel")
private val PrettyInput = Json { prettyPrint = true }

internal fun ApprovalOption.displayLabel(korean: Boolean): String =
    if (korean && id == "accept_execpolicy") "유사 명령 항상 허용" else label

internal class ApprovalChoices(
    approvals: List<ApprovalRequest>, selected: String?, private val submitted: ApprovalRequest?, private val ack: CommandAckState?,
) {
    private val resolved = submitted?.approvalId?.takeIf { ack?.ok == true }
    val remaining = approvals.filterNot { it.approvalId == resolved }
    val request = remaining.find { it.approvalId == selected } ?: when {
        resolved != null -> null
        submitted != null -> remaining.find { it.approvalId == submitted.approvalId }
            ?: remaining.firstOrNull()?.takeIf { ack?.ok == false }
        selected == null -> remaining.firstOrNull()
        else -> null
    }
    val rejected = submitted?.takeIf { ack?.ok == false }

    /**
     * Nothing is left to decide. [upToDate] says the empty list is the Mac's latest, so an answer that failed or
     * was never confirmed no longer matters. One still on its way keeps the sheet open.
     */
    fun finished(upToDate: Boolean): Boolean =
        remaining.isEmpty() && (submitted == null || ack?.ok == true || (ack != null && upToDate))
}

/** An offered label goes back exactly as it came. Anything typed is trimmed, and a blank is no answer. */
internal fun UserInputQuestion.wireAnswers(chosen: List<String>): List<String> {
    val offered = options.mapTo(HashSet()) { it.label }
    return chosen.mapNotNull { answer -> if (answer in offered) answer else answer.trim().takeIf(String::isNotEmpty) }
}

/** How many of a request's questions have an answer to send. */
internal data class QuestionAnswerProgress(val answeredCount: Int, val totalCount: Int) {
    val allAnswered: Boolean get() = answeredCount >= totalCount
    val isMultiQuestion: Boolean get() = totalCount > 1

    fun formatLabel(korean: Boolean): String =
        if (korean) "${totalCount}개 중 ${answeredCount}개 응답됨" else "$answeredCount of $totalCount answered"
}

internal object ApprovalQuestionRules {
    /**
     * The answer that the picked labels and the typed text make together. An "Other" that is chosen but still blank leaves the
     * question unanswered, so a half-finished answer cannot be sent.
     */
    fun composeAnswers(
        question: UserInputQuestion, selectedPredefined: List<String>, otherSelected: Boolean, otherText: String,
    ): List<String> {
        val typed = otherText.trim().takeIf(String::isNotEmpty)
        return when {
            question.options.isEmpty() -> question.wireAnswers(if (typed != null) listOf(typed) else selectedPredefined)
            !otherSelected -> question.wireAnswers(if (question.multiSelect) selectedPredefined else selectedPredefined.take(1))
            typed == null -> emptyList()
            question.multiSelect -> (question.wireAnswers(selectedPredefined) + typed).distinct()
            else -> listOf(typed)
        }
    }

    fun progress(questions: List<UserInputQuestion>, answers: Map<String, List<String>>): QuestionAnswerProgress =
        QuestionAnswerProgress(questions.count { it.wireAnswers(answers[it.id].orEmpty()).isNotEmpty() }, questions.size)
}

/** What the reader has picked and typed for one question with options. [ApprovalQuestionRules.composeAnswers] makes the answer of it. */
private data class QuestionDraft(val picked: List<String> = emptyList(), val other: Boolean = false, val otherText: String = "")

private val ApprovalRequest.isExitPlan get() = provider == Provider.Claude && toolName == "ExitPlanMode"

internal fun ApprovalRequest.wireAnswers(
    decision: String, answers: Map<String, List<String>>, feedback: String,
): Map<String, List<String>>? = when {
    isExitPlan && decision == "decline" && feedback.isNotBlank() -> mapOf("feedback" to listOf(feedback.trim()))
    decision in setOf("cancel", "decline") || questions.isEmpty() -> null
    else -> questions.associate { it.id to it.wireAnswers(answers[it.id].orEmpty()) }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ApprovalBottomSheet(
    approvals: List<ApprovalRequest>, allowApprovals: Boolean, enabled: Boolean, onDismiss: () -> Unit,
    submitted: ApprovalRequest?, ack: CommandAckState?, skin: ProviderChatSkin? = null,
    initialApprovalId: String? = null, workspace: String? = null, upToDate: Boolean = false,
    onResolve: (ApprovalRequest, String, Map<String, List<String>>?) -> Unit,
) {
    var selected by remember(initialApprovalId) { mutableStateOf(initialApprovalId) }
    // Never put answers (including passwords) or plan feedback in an Android saved-state bundle.
    val answersByRequestId: MutableMap<String, MutableMap<String, List<String>>> = remember { mutableMapOf() }
    val draftsByRequestId: MutableMap<String, MutableMap<String, QuestionDraft>> = remember { mutableMapOf() }
    val feedbackByRequestId = remember { mutableStateMapOf<String, String>() }
    val revisions = remember { mutableMapOf<String, ULong>() }
    val choices = ApprovalChoices(approvals, selected, submitted, ack)
    val request = choices.request
    if (choices.finished(upToDate)) {
        LaunchedEffect(Unit) { onDismiss() }
        return
    }
    val remaining = choices.remaining
    val liveIds = remaining.mapTo(mutableSetOf()) { it.approvalId }
    answersByRequestId.keys.retainAll(liveIds)
    draftsByRequestId.keys.retainAll(liveIds)
    revisions.keys.retainAll(liveIds)
    feedbackByRequestId.keys.retainAll(liveIds)
    for (pending in remaining) {
        val id = pending.approvalId
        if (revisions.put(id, pending.revision) != pending.revision) {
            answersByRequestId.remove(id)
            draftsByRequestId.remove(id)
            feedbackByRequestId.remove(id)
        }
    }
    val buttonShape = skin?.buttonShape ?: ButtonDefaults.shape
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = skin?.sheet ?: BottomSheetDefaults.ContainerColor, contentColor = skin?.ink ?: MaterialTheme.colorScheme.onSurface) {
        Column(Modifier.fillMaxWidth().navigationBarsPadding().imePadding().padding(horizontal = 16.dp, vertical = 4.dp)) {
            if (request != null) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(stringResource(R.string.approval_position, remaining.indexOf(request) + 1, remaining.size),
                        style = MaterialTheme.typography.labelLarge, color = amber())
                    if (skin != null) ProviderEmblem(request.provider, size = 18.dp, dark = skin.dark)
                    Text(request.provider.label, style = MaterialTheme.typography.labelMedium)
                }
                (request.cwd ?: workspace)?.let {
                    Text(ToolCallRules.shortPath(it), style = MaterialTheme.typography.labelSmall, maxLines = 1, overflow = TextOverflow.Ellipsis,
                        color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
            choices.rejected?.let { failed ->
                val reason = errorText(ack?.error ?: stringResource(R.string.approval_declined_by_mac))
                val title = approvalTitle(failed)?.let { stringResource(it) } ?: failed.title
                Text("$title — $reason", color = MaterialTheme.colorScheme.error, maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
            if (request == null && choices.remaining.isNotEmpty()) Text(stringResource(R.string.approval_choose_next))
            if (choices.remaining.size > 1 || (request == null && choices.remaining.isNotEmpty())) {
                Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    choices.remaining.forEachIndexed { index, approval ->
                        FilterChip(approval.approvalId == request?.approvalId, { selected = approval.approvalId },
                            enabled = submitted == null || ack != null,
                            label = { Text(stringResource(R.string.approval_request_n, index + 1)) })
                    }
                }
            }
            if (submitted != null && ack == null) Text(stringResource(R.string.waiting_for_mac), color = MaterialTheme.colorScheme.onSurfaceVariant)
            if (request == null) return@Column
            val answers = answersByRequestId.getOrPut(request.approvalId) { mutableStateMapOf() }
            val drafts = draftsByRequestId.getOrPut(request.approvalId) { mutableStateMapOf() }
            val feedback = feedbackByRequestId[request.approvalId].orEmpty()
            val offered = request.options.map { it.id }.ifEmpty { standardDecisions }
            val editable = enabled && allowApprovals
            val progress = ApprovalQuestionRules.progress(request.questions, answers)
            val answered = progress.allAnswered
            fun resolve(decision: String) {
                selected = request.approvalId
                onResolve(request, decision, request.wireAnswers(decision, answers, feedback))
            }
            HorizontalDivider()
            // Outside the scrolling part, so it is still there to explain a disabled button at the last question.
            if (progress.isMultiQuestion) QuestionProgress(progress, skin)
            key(request.approvalId, request.revision) {
                Column(Modifier.weight(1f, fill = false).fillMaxWidth().verticalScroll(rememberScrollState())
                    .padding(vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    // Claude sends only a tool name and its JSON input. The command or edit inside is what is being approved.
                    val derived = remember(request.toolName, request.toolInput) { ToolCallRules.approvalView(request.toolName, request.toolInput) }
                    Text(approvalTitle(request)?.let { stringResource(it) } ?: request.title,
                        style = MaterialTheme.typography.headlineSmall, fontFamily = skin?.titleFont)
                    (request.description ?: derived?.note)?.let { Text(it, color = MaterialTheme.colorScheme.onSurfaceVariant) }
                    (request.cwd ?: workspace)?.let {
                        Text(stringResource(R.string.workspace), style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant)
                        CodeBlock(it)
                    }
                    (request.command ?: derived?.command)?.let { ProposedCommandCard(it, skin) }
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
                        if (question.options.isNotEmpty()) QuestionChoices(question, drafts[question.id] ?: QuestionDraft(), editable, skin) {
                            drafts[question.id] = it
                            answers[question.id] = ApprovalQuestionRules.composeAnswers(question, it.picked, it.other, it.otherText)
                        } else AnswerField(answers[question.id]?.firstOrNull().orEmpty(), question.isSecret, editable, skin) {
                            answers[question.id] = listOf(it)
                        }
                    }
                    if (allowApprovals && request.isExitPlan && "decline" in offered) {
                        OutlinedTextField(feedback, { feedbackByRequestId[request.approvalId] = it },
                            Modifier.fillMaxWidth(), enabled = editable, maxLines = 4, placeholder = { Text(stringResource(R.string.plan_feedback_hint)) })
                    }
                    if (allowApprovals) for (option in request.options.filter { it.id !in standardDecisions }) {
                        val label = option.displayLabel(speaksKorean())
                        OutlinedButton(onClick = { resolve(option.id) }, enabled = enabled && answered,
                            modifier = Modifier.fillMaxWidth(), shape = buttonShape) { Text(label) }
                    }
                }
            }
            HorizontalDivider(Modifier.padding(vertical = 2.dp))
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
                        Text(stringResource(if (request.questions.isEmpty()) R.string.allow_once else R.string.submit_answer))
                    }
                }
                if ("accept_session" in offered || "cancel" in offered) {
                    HorizontalDivider(Modifier.padding(top = 6.dp))
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically) {
                        if ("accept_session" in offered) TextButton(onClick = { resolve("accept_session") },
                            enabled = enabled && answered, modifier = Modifier.weight(1f), shape = buttonShape,
                            contentPadding = PaddingValues(horizontal = 4.dp)) { Text(stringResource(R.string.allow_session)) }
                        // Cancel stops the agent's turn. Dismissing the sheet does not.
                        if ("cancel" in offered) TextButton(onClick = { resolve("cancel") }, enabled = enabled,
                            colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.onSurfaceVariant)) {
                            Text(stringResource(R.string.stop_turn))
                        }
                    }
                }
            }
        }
    }
}

/** How far through a set of questions the reader is. */
@Composable
private fun QuestionProgress(progress: QuestionAnswerProgress, skin: ProviderChatSkin?) {
    Column(Modifier.fillMaxWidth().padding(top = 8.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(progress.formatLabel(speaksKorean()), Modifier.semantics { liveRegion = LiveRegionMode.Polite },
            style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        LinearProgressIndicator(progress = { progress.answeredCount.toFloat() / progress.totalCount },
            modifier = Modifier.fillMaxWidth().height(2.dp), color = skin?.accent ?: MaterialTheme.colorScheme.primary,
            trackColor = skin?.divider ?: MaterialTheme.colorScheme.outlineVariant)
    }
}

/** The options of a question, and an "Other" that opens a field to type in. */
@Composable
private fun QuestionChoices(
    question: UserInputQuestion, draft: QuestionDraft, editable: Boolean, skin: ProviderChatSkin?, onChange: (QuestionDraft) -> Unit,
) {
    val many = question.multiSelect
    if (many) Text(stringResource(R.string.approval_choose_many),
        style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    for (option in question.options) {
        ChoiceRow(option.label, option.description, option.label in draft.picked, many, editable) { on ->
            onChange(when {
                !many -> draft.copy(picked = listOf(option.label), other = false)
                on -> draft.copy(picked = draft.picked + option.label)
                else -> draft.copy(picked = draft.picked - option.label)
            })
        }
    }
    ChoiceRow(if (speaksKorean()) "직접 입력..." else "Other...", null, draft.other, many, editable) { on ->
        onChange(if (many) draft.copy(other = on) else draft.copy(picked = emptyList(), other = true))
    }
    if (draft.other) AnswerField(draft.otherText, question.isSecret, editable, skin) { onChange(draft.copy(otherText = it)) }
}

@Composable
private fun ChoiceRow(label: String, description: String?, on: Boolean, many: Boolean, editable: Boolean, onPick: (Boolean) -> Unit) {
    val pick = if (many) Modifier.toggleable(on, enabled = editable, role = Role.Checkbox, onValueChange = onPick)
    else Modifier.selectable(on, enabled = editable, role = Role.RadioButton) { onPick(true) }
    Row(Modifier.fillMaxWidth().clip(MaterialTheme.shapes.medium).then(pick).padding(vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically) {
        if (many) Checkbox(on, null, enabled = editable) else RadioButton(on, null, enabled = editable)
        Column(Modifier.padding(start = 10.dp).weight(1f)) {
            Text(label)
            description?.let {
                Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
    }
}

@Composable
private fun AnswerField(text: String, secret: Boolean, editable: Boolean, skin: ProviderChatSkin?, onChange: (String) -> Unit) {
    OutlinedTextField(text, onChange, Modifier.fillMaxWidth(),
        readOnly = !editable, label = { Text(stringResource(R.string.approval_answer)) },
        colors = if (skin == null) OutlinedTextFieldDefaults.colors() else OutlinedTextFieldDefaults.colors(
            focusedBorderColor = skin.accent, focusedLabelColor = skin.accentInk, cursorColor = skin.accent),
        visualTransformation = if (secret) PasswordVisualTransformation() else VisualTransformation.None,
        keyboardOptions = KeyboardOptions(keyboardType = if (secret) KeyboardType.Password else KeyboardType.Text))
}

/** Every change in the thread's latest turn, or the turn diff when the harness provides one. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun DiffBottomSheet(diffs: List<Pair<String?, String>>, skin: ProviderChatSkin? = null, onDismiss: () -> Unit) {
    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = skin?.sheet ?: BottomSheetDefaults.ContainerColor, contentColor = skin?.ink ?: MaterialTheme.colorScheme.onSurface) {
        val files = remember(diffs) { diffs.flatMap { (title, patch) -> DiffRules.files(patch, title) } }
        var selected by remember(files) { mutableIntStateOf(0) }
        var wrap by remember { mutableStateOf(true) }
        Column(Modifier.fillMaxWidth().navigationBarsPadding().padding(horizontal = 16.dp, vertical = 8.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(stringResource(R.string.diff_sheet_title), Modifier.weight(1f),
                    style = MaterialTheme.typography.titleLarge, fontFamily = skin?.titleFont)
                WrapToggle(wrap) { wrap = !wrap }
            }
            if (files.isEmpty()) Text(stringResource(R.string.diff_empty), color = MaterialTheme.colorScheme.onSurfaceVariant)
            else {
                DiffFileChips(files, selected) { selected = it }
                val (title, patch) = files[selected]
                key(selected) {
                    Column(Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState())) {
                        DiffView(patch, title, wrapOverride = wrap)
                    }
                }
            }
        }
    }
}
