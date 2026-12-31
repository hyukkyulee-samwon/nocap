package com.nocap.mobile.ui

import android.util.LruCache
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.material.icons.filled.CheckBox
import androidx.compose.material.icons.filled.CheckBoxOutlineBlank
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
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
import java.io.ByteArrayOutputStream
import java.util.Locale
import kotlinx.coroutines.delay

internal sealed interface ChatCustomLink {
    val url: String
    data class Swarm(override val url: String) : ChatCustomLink
    data class Conversation(val id: String, override val url: String) : ChatCustomLink
    data class File(val path: String, override val url: String) : ChatCustomLink
}

internal val LocalChatLinkHandler = staticCompositionLocalOf<((ChatCustomLink) -> Unit)?> { null }

private fun decodePercent(input: String): String {
    if ('%' !in input) return input
    val out = ByteArrayOutputStream(input.length)
    var i = 0
    while (i < input.length) {
        val ch = input[i]
        if (ch == '%' && i + 2 < input.length) {
            val hi = input[i + 1].digitToIntOrNull(16)
            val lo = input[i + 2].digitToIntOrNull(16)
            if (hi != null && lo != null) {
                out.write((hi shl 4) or lo)
                i += 3
                continue
            }
        }
        if (ch.code < 0x80) {
            out.write(ch.code)
            i++
        } else if (Character.isHighSurrogate(ch) && i + 1 < input.length && Character.isLowSurrogate(input[i + 1])) {
            out.write(input.substring(i, i + 2).toByteArray(Charsets.UTF_8))
            i += 2
        } else {
            out.write(ch.toString().toByteArray(Charsets.UTF_8))
            i++
        }
    }
    return String(out.toByteArray(), Charsets.UTF_8)
}

internal fun parseChatCustomLink(url: String): ChatCustomLink? {
    val trimmed = url.trim()
    if (trimmed.isEmpty() || trimmed.any { it.code < 0x20 || it.code == 0x7f }) return null
    val lower = trimmed.lowercase(Locale.US)
    return when {
        lower.startsWith("sidecar:") -> {
            val rest = trimmed.substring("sidecar:".length).trimStart('/')
            if (rest.isEmpty()) null else ChatCustomLink.Swarm(trimmed)
        }
        lower.startsWith("conversation:") -> {
            val id = trimmed.substring("conversation:".length)
                .trimStart('/')
                .substringBefore('?')
                .substringBefore('#')
                .trimEnd('/')
            if (id.isEmpty()) null else ChatCustomLink.Conversation(id = id, url = trimmed)
        }
        lower.startsWith("file:") -> {
            val withoutScheme = trimmed.substring("file:".length)
                .substringBefore('?')
                .substringBefore('#')
            val rawPath = when {
                withoutScheme.startsWith("//localhost/", ignoreCase = true) ->
                    withoutScheme.substring("//localhost".length)
                withoutScheme.startsWith("///") ->
                    withoutScheme.substring(2)
                withoutScheme.startsWith("//") ->
                    withoutScheme.substring(2)
                else -> withoutScheme
            }
            val decoded = decodePercent(rawPath)
            if (decoded.isEmpty()) null else ChatCustomLink.File(path = decoded, url = trimmed)
        }
        else -> null
    }
}

/** [latin] restyles Latin runs of prose only, so a serif skin leaves Hangul and CJK in the system sans. */
internal class InlineStyles(
    val code: SpanStyle,
    val link: SpanStyle,
    val latin: SpanStyle?,
    val swarmPill: SpanStyle? = null,
)

// Only these open directly via the browser/system handler. Custom in-app links go through [parseChatCustomLink].
private val openableSchemes = listOf("https://", "http://", "mailto:")

internal fun AnnotatedString.Builder.appendInline(
    nodes: List<MdInline>,
    styles: InlineStyles,
    onCustomLink: ((ChatCustomLink) -> Unit)? = null,
) {
    for (node in nodes) when (node) {
        is MdInline.Text -> appendProse(node.text, styles.latin)
        is MdInline.Code -> withStyle(styles.code) { append(node.text) }
        is MdInline.Bold -> withStyle(SpanStyle(fontWeight = FontWeight.SemiBold)) { appendInline(node.children, styles, onCustomLink) }
        is MdInline.Italic -> withStyle(SpanStyle(fontStyle = FontStyle.Italic)) { appendInline(node.children, styles, onCustomLink) }
        is MdInline.Strike -> withStyle(SpanStyle(textDecoration = TextDecoration.LineThrough)) { appendInline(node.children, styles, onCustomLink) }
        is MdInline.Link -> {
            val custom = if (onCustomLink != null) parseChatCustomLink(node.url) else null
            when {
                custom != null -> {
                    val linkStyle = if (custom is ChatCustomLink.Swarm) {
                        styles.swarmPill ?: styles.link.copy(fontWeight = FontWeight.SemiBold)
                    } else {
                        styles.link
                    }
                    val annotation = LinkAnnotation.Clickable(
                        tag = custom.url,
                        styles = TextLinkStyles(style = linkStyle),
                    ) { onCustomLink?.invoke(custom) }
                    withLink(annotation) { appendInline(node.children, styles, onCustomLink) }
                }
                openableSchemes.any { node.url.startsWith(it, ignoreCase = true) } -> {
                    val url = node.url.replace(" ", "%20")
                    withLink(LinkAnnotation.Url(url, TextLinkStyles(style = styles.link))) {
                        appendInline(node.children, styles, onCustomLink)
                    }
                }
                else -> appendInline(node.children, styles, onCustomLink)
            }
        }
    }
}

private fun AnnotatedString.Builder.appendProse(text: String, latin: SpanStyle?) {
    if (latin == null) {
        append(text)
        return
    }
    for ((run, isLatin) in ProseRuns.split(text)) {
        if (isLatin) withStyle(latin) { append(run) } else append(run)
    }
}

/** Splits prose into Latin and non-Latin runs so each can take its own typeface. */
internal object ProseRuns {
    // Hangul, kana, CJK ideographs and their punctuation and full-width forms.
    private fun wide(char: Char) = char.code in 0x1100..0x11FF || char.code in 0x2E80..0xD7FF || char.code in 0xF900..0xFAFF ||
        char.code in 0xFE30..0xFE4F || char.code in 0xFF00..0xFFEF

    /**
     * Pairs of (text, isLatin) that join back to [text]. Spaces, digits and
     * punctuation stay with the run they follow, so a Korean sentence is one
     * run rather than one per word.
     */
    fun split(text: String): List<Pair<String, Boolean>> {
        val runs = ArrayList<Pair<String, Boolean>>()
        var start = 0
        var latin: Boolean? = null
        for ((index, char) in text.withIndex()) {
            val kind = when {
                wide(char) -> false
                char.isLetter() -> true
                else -> continue
            }
            if (latin != null && kind != latin) {
                runs += text.substring(start, index) to latin
                start = index
            }
            latin = kind
        }
        if (start < text.length) runs += text.substring(start) to (latin ?: true)
        return runs
    }
}

@Composable
private fun inlineStyles(skin: ProviderChatSkin?): InlineStyles {
    val link = skin?.link ?: MaterialTheme.colorScheme.primary
    val wash = skin?.inlineCode ?: MaterialTheme.colorScheme.onSurface.copy(alpha = .08f)
    val codeInk = skin?.inlineCodeInk ?: Color.Unspecified
    val latin = skin?.latinFont
    val swarmInk = skin?.accentInk ?: link
    val swarmBg = skin?.accent?.copy(alpha = if (skin.dark) 0.18f else 0.11f) ?: link.copy(alpha = 0.12f)
    return remember(link, wash, codeInk, latin, swarmInk, swarmBg) {
        InlineStyles(
            code = SpanStyle(color = codeInk, fontFamily = FontFamily.Monospace, fontSize = .9.em, background = wash),
            link = SpanStyle(color = link, textDecoration = TextDecoration.Underline),
            latin = latin?.let { SpanStyle(fontFamily = it) },
            swarmPill = SpanStyle(color = swarmInk, fontWeight = FontWeight.SemiBold, background = swarmBg),
        )
    }
}

@Composable
private fun rememberInline(nodes: List<MdInline>, styles: InlineStyles): AnnotatedString {
    val handler = LocalChatLinkHandler.current
    val hasHandler = handler != null
    val currentHandler by rememberUpdatedState(handler)
    return remember(nodes, styles, hasHandler) {
        val callback: ((ChatCustomLink) -> Unit)? = if (hasHandler) { link -> currentHandler?.invoke(link) } else null
        buildAnnotatedString { appendInline(nodes, styles, callback) }
    }
}

/** Parsed messages that scrolled out of view, by text and bounded by total length, so scrolling back does not parse them again. */
private val offscreenReaders by lazy {
    object : LruCache<String, Markdown.Growing>(400_000) {
        override fun sizeOf(key: String, value: Markdown.Growing): Int = key.length
    }
}

/**
 * Renders agent output. The whole message is one selection so text can be copied
 * across blocks. Inline code, quotes, links and code blocks take their colours
 * from [skin] when a provider chat is on screen.
 */
@Composable
internal fun MarkdownText(
    text: String, modifier: Modifier = Modifier, style: TextStyle = MaterialTheme.typography.bodyLarge,
    skin: ProviderChatSkin? = LocalChatSkin.current,
) {
    val reader = remember { offscreenReaders.remove(text) ?: Markdown.Growing() }
    val blocks = remember(text) { reader.parse(text) }
    val shown by rememberUpdatedState(text)
    DisposableEffect(reader) { onDispose { offscreenReaders.put(shown, reader) } }
    val styles = inlineStyles(skin)
    SelectionContainer(modifier) {
        Column(verticalArrangement = Arrangement.spacedBy(if (skin == null) 10.dp else 12.dp)) {
            MarkdownBlocks(blocks, style, styles, skin)
        }
    }
}

@Composable
private fun MarkdownBlocks(blocks: List<MdBlock>, style: TextStyle, styles: InlineStyles, skin: ProviderChatSkin?) {
    var i = 0
    while (i < blocks.size) {
        val block = blocks[i++]
        val code = if (block is MdBlock.Items && block.endsWithFence) blocks.getOrNull(i) as? MdBlock.Code else null
        if (code != null) i++
        MarkdownBlock(block, style, styles, skin, code)
    }
}

@Composable
private fun MarkdownBlock(block: MdBlock, style: TextStyle, styles: InlineStyles, skin: ProviderChatSkin?, code: MdBlock.Code?) {
    when (block) {
        is MdBlock.Paragraph -> Text(rememberInline(block.content, styles), style = style)
        is MdBlock.Heading -> {
            val size = when (block.level) {
                1 -> 22.sp
                2 -> 19.sp
                3 -> 17.sp
                else -> 16.sp
            }
            Text(rememberInline(block.content, styles), Modifier.padding(top = if (block.level <= 2) 10.dp else 6.dp),
                style = style.copy(fontSize = size, lineHeight = size * 1.38f, fontWeight = FontWeight.SemiBold))
        }
        is MdBlock.Code -> FencedCode(block.language, block.text, skin, fold = MobileTranscript.foldCode(block.text))
        is MdBlock.Rule -> HorizontalDivider(Modifier.padding(vertical = 4.dp))
        is MdBlock.Quote -> {
            val bar = skin?.quoteBar ?: MaterialTheme.colorScheme.outline
            CompositionLocalProvider(LocalContentColor provides (skin?.inkMuted ?: MaterialTheme.colorScheme.onSurfaceVariant)) {
                Column(Modifier.drawBehind { drawRect(bar, size = Size(3.dp.toPx(), size.height)) }.padding(start = 13.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    MarkdownBlocks(block.blocks, style, styles, skin)
                }
            }
        }
        is MdBlock.Items -> Column(verticalArrangement = Arrangement.spacedBy(5.dp)) {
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
                if (code != null && item === block.items.last()) FencedCode(code.language, code.text, skin, fold = MobileTranscript.foldCode(code.text))
                else Text(rememberInline(item.content, styles), Modifier.weight(1f), style = style)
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

@Composable
internal fun WrapToggle(wrap: Boolean, onToggle: () -> Unit) {
    FilterChip(selected = wrap, onClick = onToggle, label = {
        Text(stringResource(if (wrap) R.string.wrap else R.string.no_wrap))
    })
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun OutputBlock(output: String, muted: Color = MaterialTheme.colorScheme.onSurfaceVariant) {
    val preview = remember(output) { outputPreview(output) }
    var open by remember { mutableStateOf(false) }
    CodeBlock(preview.head, wrap = true)
    if (preview.omitted > 0) {
        Text(pluralStringResource(R.plurals.output_omitted, preview.omitted, preview.omitted), color = muted,
            style = MaterialTheme.typography.labelMedium)
        CodeBlock(preview.tail, wrap = true)
    }
    TextButton(onClick = { open = true }, colors = ButtonDefaults.textButtonColors(contentColor = muted),
        contentPadding = PaddingValues(horizontal = 4.dp)) { Text(stringResource(R.string.full_output)) }
    if (open) {
        val lines = remember(output) { output.lines() }
        var wrap by remember { mutableStateOf(true) }
        ModalBottomSheet(onDismissRequest = { open = false },
            sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
            Column(Modifier.fillMaxWidth().fillMaxHeight(.9f).navigationBarsPadding().padding(horizontal = 16.dp)) {
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(stringResource(R.string.output), Modifier.weight(1f), style = MaterialTheme.typography.titleMedium)
                    WrapToggle(wrap) { wrap = !wrap }
                    CopyButton(output)
                }
                HorizontalDivider()
                SelectionContainer(Modifier.weight(1f)) {
                    LazyColumn(Modifier.fillMaxSize().then(if (wrap) Modifier else Modifier.horizontalScroll(rememberScrollState())),
                        contentPadding = PaddingValues(vertical = 12.dp)) {
                        items(lines) { line ->
                            Text(line, fontFamily = FontFamily.Monospace, softWrap = wrap, style = MaterialTheme.typography.bodySmall)
                        }
                    }
                }
            }
        }
    }
}

/** Monospace content with a selectable, optionally wrapped viewport. */
@Composable
internal fun CodeBlock(text: String, modifier: Modifier = Modifier, wrap: Boolean = false) {
    SelectionContainer(modifier) {
        Text(text, if (wrap) Modifier else Modifier.horizontalScroll(rememberScrollState()), fontFamily = FontFamily.Monospace,
            softWrap = wrap, style = MaterialTheme.typography.bodySmall)
    }
}

/** One-tap copy. [compact] is the icon alone, for a row that is already full: a command line or a diff header. */
@Composable
internal fun CopyButton(
    text: String, modifier: Modifier = Modifier, color: Color = MaterialTheme.colorScheme.onSurfaceVariant, compact: Boolean = false,
) {
    // LocalClipboard needs a suspend call per copy; the manager is still the simplest fit for one tap.
    @Suppress("DEPRECATION") val clipboard = LocalClipboardManager.current
    var copied by remember { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1600)
            copied = false
        }
    }
    val copy = {
        clipboard.setText(AnnotatedString(text))
        copied = true
    }
    val icon = if (copied) Icons.Default.Check else Icons.Default.ContentCopy
    val label = stringResource(if (copied) R.string.copied else R.string.copy)
    if (compact) {
        Box(modifier.size(28.dp).clip(CircleShape).clickable(role = Role.Button, onClick = copy), contentAlignment = Alignment.Center) {
            Icon(icon, label, Modifier.size(15.dp), tint = color)
        }
        return
    }
    TextButton(onClick = copy, modifier = modifier.heightIn(min = 36.dp), contentPadding = PaddingValues(horizontal = 10.dp),
        colors = ButtonDefaults.textButtonColors(contentColor = color)) {
        Icon(icon, null, Modifier.size(14.dp))
        Spacer(Modifier.width(5.dp))
        Text(label, style = MaterialTheme.typography.labelMedium)
    }
}

/** A fenced block: language badge, one-tap copy, then the code. */
@Composable
internal fun FencedCode(language: String, code: String, skin: ProviderChatSkin? = LocalChatSkin.current, fold: Boolean = false) {
    var expanded by rememberSaveable(language) { mutableStateOf(false) }
    val muted = skin?.codeMuted ?: MaterialTheme.colorScheme.onSurfaceVariant
    Surface(Modifier.fillMaxWidth(), shape = if (skin == null) MaterialTheme.shapes.small else MaterialTheme.shapes.medium,
        color = skin?.code ?: MaterialTheme.colorScheme.surfaceContainerLow,
        contentColor = skin?.codeInk ?: MaterialTheme.colorScheme.onSurface,
        border = BorderStroke(1.dp, skin?.codeBorder ?: MaterialTheme.colorScheme.outlineVariant)) {
        Column {
            // The header is chrome, not content, so a drag-selection skips it.
            DisableSelection {
                Row(Modifier.fillMaxWidth().background(skin?.codeHeader ?: MaterialTheme.colorScheme.surfaceContainerHigh)
                    .padding(start = 12.dp, end = 2.dp), verticalAlignment = Alignment.CenterVertically) {
                    Row(Modifier.weight(1f).clickable(enabled = fold, role = Role.Button) { expanded = !expanded }.heightIn(min = 44.dp),
                        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(language.ifEmpty { stringResource(R.string.code) }, Modifier.weight(1f, fill = false), maxLines = 1,
                            fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.labelMedium, color = muted)
                        if (fold) Icon(if (expanded) Icons.Default.KeyboardArrowUp else Icons.Default.KeyboardArrowDown,
                            stringResource(if (expanded) R.string.banner_details_hide else R.string.banner_details_show), Modifier.size(18.dp), tint = muted)
                    }
                    CopyButton(code, color = muted)
                }
            }
            if (!fold || expanded) CodeBlock(code, Modifier.padding(horizontal = 12.dp, vertical = 10.dp))
        }
    }
}
