package com.nocap.mobile.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import kotlinx.coroutines.launch
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement

private val PrettyJson = Json { prettyPrint = true }

@Composable
internal fun ChatCanvas(snapshot: ThreadSnapshot?, provider: Provider, modifier: Modifier = Modifier) {
    val rows = snapshot?.items.orEmpty()
    if (rows.isEmpty()) {
        Box(modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
            Text(stringResource(if (snapshot == null) R.string.transcript_waiting else R.string.transcript_empty),
                color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        return
    }

    val list = rememberLazyListState()
    val scope = rememberCoroutineScope()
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
    val awayFromEnd by remember { derivedStateOf { list.canScrollForward } }
    Box(modifier.fillMaxWidth()) {
        CompositionLocalProvider(LocalAccent provides provider.accent()) {
            LazyColumn(Modifier.fillMaxSize(), state = list,
                contentPadding = PaddingValues(horizontal = 14.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp)) {
                items(rows, key = { it.id }) { item -> ChatRow(item, provider) }
                item(key = 0) { Spacer(Modifier.height(1.dp)) }
            }
        }
        // Floats over the transcript so it never shifts the composer.
        AnimatedVisibility(!following && awayFromEnd, Modifier.align(Alignment.BottomCenter).padding(bottom = 10.dp),
            enter = fadeIn(), exit = fadeOut()) {
            SmallFloatingActionButton(onClick = {
                following = true
                scope.launch { list.animateScrollToItem(rows.size) }
            }, shape = CircleShape, containerColor = MaterialTheme.colorScheme.surfaceContainerHigh,
                contentColor = MaterialTheme.colorScheme.onSurface) {
                Icon(Icons.Default.KeyboardArrowDown, stringResource(R.string.scroll_to_latest))
            }
        }
    }
}

@Composable
private fun ChatRow(item: ChatItem, provider: Provider) {
    when (item.kind) {
        "message" -> if (item.role == "user") {
            // What the user typed is shown verbatim: a glob or a snake_case name is not emphasis.
            Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.CenterEnd) {
                Surface(Modifier.padding(start = 36.dp), shape = RoundedCornerShape(18.dp, 18.dp, 5.dp, 18.dp),
                    color = provider.brand.copy(alpha = .12f), contentColor = MaterialTheme.colorScheme.onSurface,
                    border = BorderStroke(1.dp, provider.brand.copy(alpha = .32f))) {
                    SelectionContainer {
                        Text(item.text, Modifier.padding(horizontal = 14.dp, vertical = 9.dp), style = MaterialTheme.typography.bodyLarge)
                    }
                }
            }
        } else Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(5.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                BrandDot(provider)
                Text(if (item.role == "assistant") provider.label else SettingsRules.prettify(item.role),
                    color = provider.accent(), style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold)
            }
            MarkdownText(item.text)
        }
        "reasoning", "tool_call", "subagent" -> {
            var expanded by rememberSaveable(item.id) { mutableStateOf(false) }
            val reasoning = item.kind == "reasoning"
            val heading = when {
                reasoning -> reasoningLabel(provider)
                item.kind == "subagent" -> item.title ?: item.toolName ?: stringResource(R.string.subagent)
                else -> item.title ?: item.toolName ?: stringResource(R.string.tool_call)
            }
            // Harnesses title every reasoning item with the same generic word; only a real summary is worth showing.
            val detail = item.title?.takeIf { reasoning && it !in setOf("Thinking", "Reasoning", "Thought") }
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Disclosure(heading, detail, item.status, expanded) { expanded = !expanded }
                if (expanded) ChatCard {
                    item.toolName?.takeIf { it != heading }?.let { Text(it, fontWeight = FontWeight.SemiBold) }
                    item.command?.let { CodeBlock(it) }
                    item.cwd?.let { Text(it, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant) }
                    if (item.text.isNotEmpty()) MarkdownText(item.text, style = MaterialTheme.typography.bodyMedium)
                    item.metadata?.let { RawDetails(it) }
                }
            }
        }
        "command" -> Terminal(item.command ?: item.title ?: stringResource(R.string.command), item.cwd, item.text)
        "diff", "file_change" -> ChatCard {
            DiffView(item.diff ?: item.text, item.title ?: stringResource(if (item.kind == "file_change") R.string.file_change else R.string.diff))
        }
        "plan" -> ChatCard {
            Text(item.title ?: stringResource(R.string.plan), style = MaterialTheme.typography.titleSmall)
            if (item.text.isNotEmpty()) MarkdownText(item.text, style = MaterialTheme.typography.bodyMedium)
            item.planSteps.forEachIndexed { index, step -> PlanRow(index + 1, step, provider) }
        }
        else -> ChatCard {
            val error = item.kind == "error"
            Text(item.title ?: when (item.kind) {
                "error" -> stringResource(R.string.error)
                "artifact" -> stringResource(R.string.artifact)
                else -> SettingsRules.prettify(item.kind)
            }, color = if (error) MaterialTheme.colorScheme.error else provider.accent(), style = MaterialTheme.typography.titleSmall)
            if (item.text.isNotEmpty()) MarkdownText(item.text, style = MaterialTheme.typography.bodyMedium)
            item.metadata?.let { RawDetails(it) }
        }
    }
}

/** A collapsed step in the transcript: chevron, label, and a spinner or a status word. */
@Composable
private fun Disclosure(heading: String, detail: String?, status: String?, expanded: Boolean, onToggle: () -> Unit) {
    Surface(onClick = onToggle, shape = CircleShape, color = MaterialTheme.colorScheme.surface,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant)) {
        Row(Modifier.padding(start = 6.dp, end = 12.dp, top = 6.dp, bottom = 6.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp)) {
            Icon(if (expanded) Icons.Default.KeyboardArrowDown else Icons.AutoMirrored.Filled.KeyboardArrowRight, null,
                Modifier.size(18.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
            Text(heading, style = MaterialTheme.typography.labelLarge, maxLines = 1, overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f, fill = false))
            detail?.let {
                Text(it, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
            }
            if (isRunningStatus(status)) {
                CircularProgressIndicator(Modifier.padding(start = 2.dp).size(12.dp), strokeWidth = 1.5.dp,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
            } else statusLabel(status)?.let {
                Text("· $it", style = MaterialTheme.typography.labelMedium, maxLines = 1,
                    color = if (status in setOf("failed", "error")) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
    }
}

/** Harness metadata is for debugging, so it stays behind a "Raw" toggle. */
@Composable
private fun RawDetails(metadata: JsonElement) {
    var shown by rememberSaveable { mutableStateOf(false) }
    TextButton(onClick = { shown = !shown }, contentPadding = PaddingValues(horizontal = 8.dp),
        colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.onSurfaceVariant)) {
        Text(stringResource(if (shown) R.string.raw_hide else R.string.raw_show), style = MaterialTheme.typography.labelMedium)
    }
    if (shown) FencedCode("json", remember(metadata) { PrettyJson.encodeToString(JsonElement.serializer(), metadata) })
}

@Composable
private fun PlanRow(number: Int, step: PlanStep, provider: Provider) {
    val done = step.status == "completed"
    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        // Marker and number sit in fixed-width slots so every step text starts on the same column.
        Box(Modifier.padding(top = 2.dp).size(18.dp), contentAlignment = Alignment.Center) {
            when {
                done -> Icon(Icons.Default.Check, stringResource(R.string.status_done), Modifier.size(16.dp), tint = provider.accent())
                isRunningStatus(step.status) -> CircularProgressIndicator(Modifier.size(13.dp), strokeWidth = 1.5.dp, color = provider.accent())
                else -> Box(Modifier.size(9.dp).border(1.5.dp, MaterialTheme.colorScheme.outline, CircleShape))
            }
        }
        Text("$number.", Modifier.width(26.dp), textAlign = TextAlign.End, style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant)
        Text(step.step, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium,
            color = if (done) MaterialTheme.colorScheme.onSurfaceVariant else LocalContentColor.current,
            textDecoration = if (done) TextDecoration.LineThrough else null)
    }
}

@Composable
private fun ChatCard(content: @Composable ColumnScope.() -> Unit) {
    Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.medium, color = MaterialTheme.colorScheme.surface,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant.copy(alpha = .6f))) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp), content = content)
    }
}

@Composable
internal fun Terminal(command: String, cwd: String?, output: String) {
    Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.medium, color = Color(0xFF18181B),
        contentColor = Color(0xFFF4F4F5), border = BorderStroke(1.dp, Color(0xFF3F3F46))) {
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

/** A unified diff with a "file  +N −M" header above it. */
@Composable
internal fun DiffView(diff: String, title: String? = null) {
    val summary = remember(diff) { DiffRules.summarize(diff) }
    val name = when (summary.files.size) {
        0 -> title ?: stringResource(R.string.diff)
        1 -> summary.files[0].substringAfterLast('/')
        else -> stringResource(R.string.diff_files, summary.files.size)
    }
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(name, Modifier.weight(1f), style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold,
                maxLines = 1, overflow = TextOverflow.Ellipsis)
            DiffCount(summary)
        }
        DiffText(diff, summary)
    }
}

@Composable
internal fun DiffCount(summary: DiffSummary) {
    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        Text("+${summary.added}", color = Provider.Codex.accent(), fontFamily = FontFamily.Monospace,
            style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold)
        Text("−${summary.removed}", color = MaterialTheme.colorScheme.error, fontFamily = FontFamily.Monospace,
            style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold)
    }
}

@Composable
internal fun DiffText(diff: String, summary: DiffSummary = remember(diff) { DiffRules.summarize(diff) }) {
    val plus = Provider.Codex.accent()
    val minus = MaterialTheme.colorScheme.error
    val meta = MaterialTheme.colorScheme.secondary
    val plusWash = Provider.Codex.brand.copy(alpha = .12f)
    val minusWash = minus.copy(alpha = .12f)
    val rendered = remember(diff, plus, minus, meta) {
        buildAnnotatedString {
            diff.split('\n').forEachIndexed { index, line ->
                if (index > 0) append('\n')
                when (summary.kinds.getOrNull(index)) {
                    // File headers and hunk markers are structure, not changes.
                    DiffLine.Header, DiffLine.Hunk -> withStyle(SpanStyle(color = meta, fontWeight = FontWeight.SemiBold)) { append(line) }
                    DiffLine.Added -> withStyle(SpanStyle(color = plus)) { append(line) }
                    DiffLine.Removed -> withStyle(SpanStyle(color = minus)) { append(line) }
                    else -> append(line)
                }
            }
        }
    }
    var layout by remember { mutableStateOf<TextLayoutResult?>(null) }
    SelectionContainer {
        // fillMaxWidth before the scroll gives the text a minimum width, so the
        // line tints reach the edge even when every line is short.
        Text(rendered, Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).drawBehind {
            val result = layout ?: return@drawBehind
            for (line in 0 until minOf(result.lineCount, summary.kinds.size)) {
                val wash = when (summary.kinds[line]) {
                    DiffLine.Added -> plusWash
                    DiffLine.Removed -> minusWash
                    else -> continue
                }
                val top = result.getLineTop(line)
                drawRect(wash, Offset(0f, top), Size(size.width, result.getLineBottom(line) - top))
            }
        }, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall, softWrap = false,
            onTextLayout = { layout = it })
    }
}
