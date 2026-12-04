package com.nocap.mobile.ui

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.*

@Composable
internal fun ChatCanvas(snapshot: ThreadSnapshot?, provider: Provider, modifier: Modifier = Modifier) {
    val rows = snapshot?.items.orEmpty()
    if (rows.isEmpty()) {
        Box(modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
            Text(if (snapshot == null) "Waiting for transcript…" else "Start the conversation",
                color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        return
    }

    val list = rememberLazyListState()
    val threshold = with(LocalDensity.current) { 72.dp.roundToPx() }
    var following by rememberSaveable { mutableStateOf(true) }
    LaunchedEffect(list, threshold) {
        snapshotFlow {
            val layout = list.layoutInfo
            val last = layout.visibleItemsInfo.lastOrNull()
            val nearEnd = last != null && last.index >= layout.totalItemsCount - 2 &&
                last.offset + last.size <= layout.viewportEndOffset + threshold
            list.isScrollInProgress to nearEnd
        }.collect { (scrolling, nearEnd) ->
            if (scrolling) following = nearEnd
        }
    }
    LaunchedEffect(rows.size, rows.last(), following) {
        // Anchor the small footer so even a single, screen-tall streaming
        // message follows to its final line. A forward list leaves history
        // stationary as text is appended below the reader.
        if (following && !list.isScrollInProgress) list.requestScrollToItem(rows.size)
    }
    LazyColumn(modifier.fillMaxWidth(), state = list,
        contentPadding = PaddingValues(horizontal = 14.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)) {
        items(rows, key = { it.id }) { item -> ChatRow(item, provider) }
        item(key = 0) { Spacer(Modifier.height(1.dp)) }
    }
}

@Composable
private fun ChatRow(item: ChatItem, provider: Provider) {
    when (item.kind) {
        "message" -> {
            val user = item.role == "user"
            Column(Modifier.fillMaxWidth(), horizontalAlignment = if (user) Alignment.End else Alignment.Start) {
                Text(if (user) "You" else if (item.role == "assistant") provider.label else item.role,
                    color = if (user) MaterialTheme.colorScheme.onSurfaceVariant else provider.accent(),
                    style = MaterialTheme.typography.labelMedium)
                if (user) {
                    Surface(Modifier.padding(start = 28.dp, top = 4.dp), shape = MaterialTheme.shapes.large,
                        color = MaterialTheme.colorScheme.surfaceVariant) {
                        Column(Modifier.padding(horizontal = 14.dp, vertical = 9.dp)) { MessageText(item.text) }
                    }
                } else MessageText(item.text)
            }
        }
        "reasoning", "tool_call", "subagent" -> {
            var expanded by rememberSaveable(item.id) { mutableStateOf(false) }
            val heading = item.title ?: item.toolName ?: when (item.kind) {
                "reasoning" -> "Thinking"
                "subagent" -> "Subagent"
                else -> "Tool call"
            }
            Column {
                AssistChip(onClick = { expanded = !expanded }, label = {
                    Text(listOfNotNull(if (expanded) "▾ $heading" else "▸ $heading", item.status).joinToString(" · "))
                })
                if (expanded) ChatCard {
                    item.toolName?.takeIf { it != heading }?.let { Text(it, fontWeight = FontWeight.SemiBold) }
                    item.command?.let { CodeBlock(it) }
                    item.cwd?.let { Text(it, style = MaterialTheme.typography.labelSmall) }
                    if (item.text.isNotEmpty()) MessageText(item.text)
                    item.metadata?.let { CodeBlock(it.toString()) }
                }
            }
        }
        "command" -> Terminal(item.command ?: item.title ?: "Command", item.cwd, item.text)
        "diff", "file_change" -> ChatCard {
            Text(item.title ?: if (item.kind == "file_change") "File change" else "Diff",
                style = MaterialTheme.typography.labelLarge)
            DiffText(item.diff ?: item.text)
        }
        "plan" -> ChatCard {
            Text(item.title ?: "Plan", style = MaterialTheme.typography.titleSmall)
            if (item.text.isNotEmpty()) MessageText(item.text)
            item.planSteps.forEachIndexed { index, step ->
                val marker = when (step.status) {
                    "completed" -> "✓"
                    "inProgress", "in_progress" -> "◉"
                    else -> "○"
                }
                Text("$marker   ${index + 1}. ${step.step}", style = MaterialTheme.typography.bodyMedium)
            }
        }
        else -> ChatCard {
            val error = item.kind == "error"
            Text(item.title ?: if (error) "Error" else if (item.kind == "artifact") "Artifact" else item.kind,
                color = if (error) MaterialTheme.colorScheme.error else provider.accent(),
                style = MaterialTheme.typography.titleSmall)
            if (item.text.isNotEmpty()) MessageText(item.text)
            item.metadata?.let { CodeBlock(it.toString()) }
        }
    }
}

@Composable
private fun ChatCard(content: @Composable ColumnScope.() -> Unit) {
    Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.medium, color = MaterialTheme.colorScheme.surface) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(5.dp), content = content)
    }
}

@Composable
internal fun Terminal(command: String, cwd: String?, output: String) {
    Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.medium, color = Color(0xFF18181B),
        contentColor = Color(0xFFF4F4F5)) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(5.dp)) {
            cwd?.let { Text(it, color = Color(0xFFA1A1AA), style = MaterialTheme.typography.labelSmall) }
            CodeBlock(command)
            if (output.isNotEmpty()) {
                HorizontalDivider(color = Color(0xFF3F3F46))
                CodeBlock(output)
            }
        }
    }
}

@Composable
internal fun CodeBlock(text: String) {
    SelectionContainer {
        Text(text, Modifier.horizontalScroll(rememberScrollState()), fontFamily = FontFamily.Monospace,
            softWrap = false, style = MaterialTheme.typography.bodySmall)
    }
}

private data class Segment(val text: String, val code: Boolean, val language: String)

private fun fencedSegments(text: String): List<Segment> = buildList {
    val lines = mutableListOf<String>()
    var code = false
    var language = ""
    for (line in text.lineSequence()) {
        if (line.trimStart().startsWith("```")) {
            if (lines.isNotEmpty()) add(Segment(lines.joinToString("\n"), code, language))
            lines.clear()
            code = !code
            language = if (code) line.trim().removePrefix("```").trim() else ""
        } else lines.add(line)
    }
    if (lines.isNotEmpty()) add(Segment(lines.joinToString("\n"), code, language))
}

@Composable
private fun MessageText(text: String) {
    val segments = remember(text) { fencedSegments(text) }
    segments.forEach { segment ->
        if (segment.code) {
            Surface(Modifier.fillMaxWidth().padding(vertical = 4.dp), shape = MaterialTheme.shapes.small,
                color = MaterialTheme.colorScheme.surfaceVariant) {
                Column(Modifier.padding(10.dp)) {
                    if (segment.language.isNotEmpty()) Text(segment.language, style = MaterialTheme.typography.labelSmall)
                    CodeBlock(segment.text)
                }
            }
        } else SelectionContainer { Text(segment.text, style = MaterialTheme.typography.bodyLarge) }
    }
}

@Composable
internal fun DiffText(diff: String) {
    val plus = Provider.Codex.accent()
    val minus = MaterialTheme.colorScheme.error
    val rendered = remember(diff, plus, minus) {
        buildAnnotatedString {
            diff.lineSequence().forEachIndexed { index, line ->
                if (index > 0) append('\n')
                when {
                    line.startsWith('+') -> withStyle(SpanStyle(color = plus)) { append(line) }
                    line.startsWith('-') -> withStyle(SpanStyle(color = minus)) { append(line) }
                    else -> append(line)
                }
            }
        }
    }
    SelectionContainer {
        Text(rendered, Modifier.horizontalScroll(rememberScrollState()), fontFamily = FontFamily.Monospace,
            style = MaterialTheme.typography.bodySmall, softWrap = false)
    }
}
