package com.nocap.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.CheckBox
import androidx.compose.material.icons.filled.CheckBoxOutlineBlank
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import com.nocap.mobile.R
import kotlinx.coroutines.delay

private class InlineStyles(val code: SpanStyle, val link: SpanStyle)

// Only these open from a transcript. Anything else (intent:, file:, javascript:) stays plain text.
private val openableSchemes = listOf("https://", "http://", "mailto:")

private fun AnnotatedString.Builder.appendInline(nodes: List<MdInline>, styles: InlineStyles) {
    for (node in nodes) when (node) {
        is MdInline.Text -> append(node.text)
        is MdInline.Code -> withStyle(styles.code) { append(node.text) }
        is MdInline.Bold -> withStyle(SpanStyle(fontWeight = FontWeight.SemiBold)) { appendInline(node.children, styles) }
        is MdInline.Italic -> withStyle(SpanStyle(fontStyle = FontStyle.Italic)) { appendInline(node.children, styles) }
        is MdInline.Strike -> withStyle(SpanStyle(textDecoration = TextDecoration.LineThrough)) { appendInline(node.children, styles) }
        is MdInline.Link ->
            if (openableSchemes.any { node.url.startsWith(it, ignoreCase = true) }) {
                withLink(LinkAnnotation.Url(node.url, TextLinkStyles(style = styles.link))) { appendInline(node.children, styles) }
            } else appendInline(node.children, styles)
    }
}

@Composable
private fun inlineStyles(): InlineStyles {
    val accent = LocalAccent.current.takeIf { it != Color.Unspecified } ?: MaterialTheme.colorScheme.primary
    val wash = MaterialTheme.colorScheme.onSurface.copy(alpha = .08f)
    return remember(accent, wash) {
        InlineStyles(
            code = SpanStyle(fontFamily = FontFamily.Monospace, fontSize = .9.em, background = wash),
            link = SpanStyle(color = accent, textDecoration = TextDecoration.Underline),
        )
    }
}

@Composable
private fun rememberInline(nodes: List<MdInline>, styles: InlineStyles): AnnotatedString =
    remember(nodes, styles) { buildAnnotatedString { appendInline(nodes, styles) } }

/** Renders agent output. The whole message is one selection so text can be copied across blocks. */
@Composable
internal fun MarkdownText(text: String, modifier: Modifier = Modifier, style: TextStyle = MaterialTheme.typography.bodyLarge) {
    val blocks = remember(text) { Markdown.parse(text) }
    val styles = inlineStyles()
    SelectionContainer(modifier) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            for (block in blocks) MarkdownBlock(block, style, styles)
        }
    }
}

@Composable
private fun MarkdownBlock(block: MdBlock, style: TextStyle, styles: InlineStyles) {
    when (block) {
        is MdBlock.Paragraph -> Text(rememberInline(block.content, styles), style = style)
        is MdBlock.Heading -> {
            val size = when (block.level) {
                1 -> 22.sp
                2 -> 19.sp
                3 -> 17.sp
                else -> 16.sp
            }
            Text(rememberInline(block.content, styles), Modifier.padding(top = if (block.level <= 2) 6.dp else 2.dp),
                style = style.copy(fontSize = size, lineHeight = size * 1.3f, fontWeight = FontWeight.SemiBold))
        }
        is MdBlock.Code -> FencedCode(block.language, block.text)
        is MdBlock.Rule -> HorizontalDivider(Modifier.padding(vertical = 4.dp))
        is MdBlock.Quote -> {
            val bar = MaterialTheme.colorScheme.outline
            CompositionLocalProvider(LocalContentColor provides MaterialTheme.colorScheme.onSurfaceVariant) {
                Column(Modifier.drawBehind { drawRect(bar, size = Size(3.dp.toPx(), size.height)) }.padding(start = 13.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    for (inner in block.blocks) MarkdownBlock(inner, style, styles)
                }
            }
        }
        is MdBlock.Items -> Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
            for (item in block.items) Row(Modifier.padding(start = (item.depth.coerceAtMost(5) * 16).dp)) {
                // A fixed marker column keeps wrapped lines and multi-digit numbers aligned.
                Box(Modifier.widthIn(min = 24.dp).padding(end = 6.dp), contentAlignment = Alignment.TopEnd) {
                    when {
                        item.checked != null -> Icon(
                            if (item.checked) Icons.Default.CheckBox else Icons.Default.CheckBoxOutlineBlank, null,
                            Modifier.padding(top = 3.dp).size(16.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
                        else -> Text(item.marker ?: when (item.depth) {
                            0 -> "•"
                            1 -> "◦"
                            else -> "▪"
                        }, style = style, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                }
                Text(rememberInline(item.content, styles), Modifier.weight(1f), style = style)
            }
        }
        is MdBlock.Table -> MarkdownTable(block, style, styles)
    }
}

@Composable
private fun MarkdownTable(table: MdBlock.Table, style: TextStyle, styles: InlineStyles) {
    val columns = table.header.size
    if (columns == 0) return
    val line = MaterialTheme.colorScheme.outlineVariant
    val head = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = .55f)
    val widest = with(LocalDensity.current) { 280.dp.roundToPx() }
    val cellStyle = style.copy(fontSize = 14.sp, lineHeight = 20.sp)
    Surface(shape = MaterialTheme.shapes.small, border = BorderStroke(1.dp, line), color = Color.Transparent) {
        Layout(modifier = Modifier.horizontalScroll(rememberScrollState()), content = {
            for ((index, row) in (listOf(table.header) + table.rows).withIndex()) {
                for ((column, cell) in row.withIndex()) {
                    val align = table.alignments.getOrElse(column) { MdAlign.Start }
                    Box(
                        Modifier
                            .then(if (index == 0) Modifier.background(head) else Modifier)
                            .drawBehind {
                                if (index > 0) drawLine(line, Offset.Zero, Offset(size.width, 0f), 1.dp.toPx())
                            }
                            .padding(horizontal = 10.dp, vertical = 6.dp),
                        contentAlignment = when (align) {
                            MdAlign.Start -> Alignment.TopStart
                            MdAlign.Center -> Alignment.TopCenter
                            MdAlign.End -> Alignment.TopEnd
                        },
                    ) {
                        Text(rememberInline(cell, styles), textAlign = when (align) {
                            MdAlign.Start -> TextAlign.Start
                            MdAlign.Center -> TextAlign.Center
                            MdAlign.End -> TextAlign.End
                        }, style = if (index == 0) cellStyle.copy(fontWeight = FontWeight.SemiBold) else cellStyle)
                    }
                }
            }
        }) { cells, constraints ->
            // Columns take their natural width up to a cap, then every cell is
            // measured to its grid slot so backgrounds and rules line up.
            val rows = cells.size / columns
            val widths = IntArray(columns) { column ->
                (0 until rows).maxOf { cells[it * columns + column].maxIntrinsicWidth(Constraints.Infinity) }.coerceAtMost(widest)
            }
            val heights = IntArray(rows) { row ->
                (0 until columns).maxOf { cells[row * columns + it].minIntrinsicHeight(widths[it]) }
            }
            val placed = cells.mapIndexed { index, cell ->
                cell.measure(Constraints.fixed(widths[index % columns], heights[index / columns]))
            }
            layout(widths.sum().coerceAtLeast(constraints.minWidth), heights.sum()) {
                var y = 0
                for (row in 0 until rows) {
                    var x = 0
                    for (column in 0 until columns) {
                        placed[row * columns + column].place(x, y)
                        x += widths[column]
                    }
                    y += heights[row]
                }
            }
        }
    }
}

/** Monospace text that scrolls sideways instead of wrapping. */
@Composable
internal fun CodeBlock(text: String, modifier: Modifier = Modifier) {
    SelectionContainer(modifier) {
        Text(text, Modifier.horizontalScroll(rememberScrollState()), fontFamily = FontFamily.Monospace,
            softWrap = false, style = MaterialTheme.typography.bodySmall)
    }
}

@Composable
internal fun CopyButton(text: String, modifier: Modifier = Modifier) {
    // LocalClipboard needs a suspend call per copy; the manager is still the simplest fit for one tap.
    @Suppress("DEPRECATION") val clipboard = LocalClipboardManager.current
    var copied by remember { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1600)
            copied = false
        }
    }
    TextButton(onClick = {
        clipboard.setText(AnnotatedString(text))
        copied = true
    }, modifier = modifier.heightIn(min = 36.dp), contentPadding = PaddingValues(horizontal = 10.dp),
        colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.onSurfaceVariant)) {
        Icon(if (copied) Icons.Default.Check else Icons.Default.ContentCopy, null, Modifier.size(14.dp))
        Spacer(Modifier.width(5.dp))
        Text(stringResource(if (copied) R.string.copied else R.string.copy), style = MaterialTheme.typography.labelMedium)
    }
}

/** A fenced block: language badge, one-tap copy, then the code. */
@Composable
internal fun FencedCode(language: String, code: String) {
    Surface(Modifier.fillMaxWidth(), shape = MaterialTheme.shapes.small,
        color = MaterialTheme.colorScheme.surfaceContainerLow, contentColor = MaterialTheme.colorScheme.onSurface,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant)) {
        Column {
            // The header is chrome, not content, so a drag-selection skips it.
            DisableSelection {
                Row(Modifier.fillMaxWidth().background(MaterialTheme.colorScheme.surfaceContainerHigh).padding(start = 12.dp, end = 2.dp),
                    verticalAlignment = Alignment.CenterVertically) {
                    Text(language.ifEmpty { stringResource(R.string.code) }, Modifier.weight(1f), maxLines = 1,
                        fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.labelMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant)
                    CopyButton(code)
                }
            }
            CodeBlock(code, Modifier.padding(horizontal = 12.dp, vertical = 10.dp))
        }
    }
}
