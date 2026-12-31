package com.nocap.mobile.ui

/*
 * A small Markdown reader for chat transcripts. It covers what coding agents
 * actually emit (headings, emphasis, inline code, lists, quotes, links, pipe
 * tables and fenced code) and never fails: anything it does not recognise is
 * kept as literal text. An unclosed fence is treated as code so a reply that
 * is still streaming renders sensibly.
 *
 * This file has no Android or Compose imports so it runs in plain JVM tests.
 */

internal sealed interface MdInline {
    data class Text(val text: String) : MdInline
    data class Code(val text: String) : MdInline
    data class Bold(val children: List<MdInline>) : MdInline
    data class Italic(val children: List<MdInline>) : MdInline
    data class Strike(val children: List<MdInline>) : MdInline
    data class Link(val children: List<MdInline>, val url: String) : MdInline
}

internal enum class MdAlign { Start, Center, End }

/** [marker] is null for a bullet and e.g. "3." for an ordered item. [checked] is set for task items. */
internal data class MdListItem(
    val depth: Int,
    val marker: String?,
    val checked: Boolean?,
    val content: List<MdInline>,
)

internal sealed interface MdBlock {
    data class Heading(val level: Int, val content: List<MdInline>) : MdBlock
    data class Paragraph(val content: List<MdInline>) : MdBlock
    /** When [endsWithFence] is true, the next Code block belongs to the last marker. */
    data class Items(val items: List<MdListItem>, val endsWithFence: Boolean = false) : MdBlock
    data class Quote(val blocks: List<MdBlock>) : MdBlock
    data class Code(val language: String, val text: String) : MdBlock
    data class Table(
        val header: List<List<MdInline>>,
        val rows: List<List<List<MdInline>>>,
        val alignments: List<MdAlign>,
    ) : MdBlock
    data object Rule : MdBlock
}

internal fun List<MdInline>.plainText(): String = buildString {
    fun walk(nodes: List<MdInline>) {
        for (node in nodes) when (node) {
            is MdInline.Text -> append(node.text)
            is MdInline.Code -> append(node.text)
            is MdInline.Bold -> walk(node.children)
            is MdInline.Italic -> walk(node.children)
            is MdInline.Strike -> walk(node.children)
            is MdInline.Link -> walk(node.children)
        }
    }
    walk(this@plainText)
}

internal object Markdown {
    private const val MAX_NESTING = 6
    // Bounds the search for a closing delimiter so pathological input stays linear-ish.
    private const val MAX_SPAN = 4_000
    private val labelEnd = Regex("[\\p{P}\\p{S}]")

    private val heading = Regex("^ {0,3}(#{1,6})(?:[ \\t]+(.*?))?(?:[ \\t]+#+)?[ \\t]*$")
    private val rule = Regex("^ {0,3}(?:(?:\\*[ \\t]*){3,}|(?:-[ \\t]*){3,}|(?:_[ \\t]*){3,})$")
    private val listItem = Regex("^([ \\t]*)(?:([-*+])|(\\d{1,9})([.)]))[ \\t]+(.*)$")
    /** "> 200 ms" compares, "> note" quotes. */
    private val quoteInTable = Regex("^[ \\t]*> +[^ \\d~\$€₩]")
    private val task = Regex("\\[([ xX])][ \\t]")
    private val fence = Regex("^([ \\t]*)(`{3,}|~{3,})(.*)$")
    private val tableDelimiter = Regex("^[ \\t]*\\|?[ \\t]*:?-+:?[ \\t]*(?:\\|[ \\t]*:?-+:?[ \\t]*)*\\|?[ \\t]*$")
    private val lineBreakTag = Regex("^<br[ \\t]*/?>", RegexOption.IGNORE_CASE)
    private val entities = mapOf(
        "&amp;" to "&", "&lt;" to "<", "&gt;" to ">", "&quot;" to "\"", "&#39;" to "'", "&apos;" to "'", "&nbsp;" to "\u00A0",
    )

    fun parse(text: String): List<MdBlock> = blocks(text.replace("\r\n", "\n").replace('\r', '\n').split('\n'), 0)

    fun inline(text: String): List<MdInline> = Inline(text).parse(0, text.length, 0)

    /**
     * Reads a text that grows, as a streaming reply does, without reading its settled start again.
     * The result always equals [Markdown.parse], also when the text is rewritten instead of extended;
     * blocks that more text can no longer change keep their instance from one call to the next.
     */
    class Growing {
        private var source = ""
        private var result: List<MdBlock> = emptyList()
        // The blocks before [settledEnd], a character offset into [source] where another block starts.
        private var settled: List<MdBlock> = emptyList()
        private var settledEnd = 0
        // The lines up to here are what ended the last settled block. Without them a paragraph would run on
        // into whatever took their place, so a text that differs before this point is read from the start.
        private var guardEnd = 0

        fun parse(text: String): List<MdBlock> {
            if (text == source) return result
            if ('\r' in text) {
                unsettle()
                result = Markdown.parse(text)
            } else {
                if (!text.regionMatches(0, source, 0, guardEnd)) unsettle()
                val lines = text.substring(settledEnd).split('\n')
                val starts = ArrayList<Int>()
                val tail = blocks(lines, 0, starts)
                result = settled + tail
                // Only the last line can still change, and a block looks at most one line past the start
                // of the block after it (a table's delimiter row).
                val open = starts.indexOfLast { it >= 0 && it + 2 < lines.size }
                if (open > 0) {
                    settled = settled + tail.subList(0, open)
                    for (index in 0 until starts[open]) settledEnd += lines[index].length + 1
                    guardEnd = settledEnd + lines[starts[open]].length + 1 + lines[starts[open] + 1].length + 1
                }
            }
            source = text
            return result
        }

        private fun unsettle() {
            settled = emptyList()
            settledEnd = 0
            guardEnd = 0
        }
    }

    // ---- blocks ---------------------------------------------------------

    // The first character that is not indentation. Each pattern below needs a particular one, which
    // rules out nearly every line of prose without running a regex.
    private fun firstMark(line: String): Char = line.firstOrNull { it != ' ' && it != '\t' } ?: ' '

    private fun headingOf(line: String): MatchResult? = if (firstMark(line) == '#') heading.matchEntire(line) else null

    private fun isRule(line: String): Boolean = when (firstMark(line)) {
        '*', '-', '_' -> rule.matches(line)
        else -> false
    }

    private fun listItemOf(line: String): MatchResult? {
        val mark = firstMark(line)
        // Android's \d also matches digits outside the BMP, which begin with a surrogate.
        return if (mark == '-' || mark == '*' || mark == '+' || mark.isDigit() || mark.isSurrogate()) listItem.matchEntire(line) else null
    }

    private fun indentOf(prefix: String) = prefix.fold(0) { width, c -> width + if (c == '\t') 4 else 1 }

    fun taskAt(text: String, at: Int): MatchResult? = if (text.getOrNull(at) == '[') task.matchAt(text, at) else null

    fun openingFence(line: String): MatchResult? = when (firstMark(line)) {
        '`', '~' -> fence.matchEntire(line)?.takeUnless { it.groupValues[2][0] == '`' && '`' in it.groupValues[3] }
        else -> null
    }

    private fun isQuote(line: String) = line.trimStart().startsWith(">")

    private fun splitRow(line: String): List<String> {
        var body = line.trim()
        if (body.startsWith("|")) body = body.substring(1)
        if (body.endsWith("|") && !body.endsWith("\\|")) body = body.dropLast(1)
        val cells = mutableListOf<String>()
        val cell = StringBuilder()
        var i = 0
        while (i < body.length) {
            val c = body[i]
            when {
                c == '\\' && i + 1 < body.length && body[i + 1] == '|' -> { cell.append('|'); i += 2 }
                c == '|' -> { cells += cell.toString().trim(); cell.setLength(0); i++ }
                else -> { cell.append(c); i++ }
            }
        }
        cells += cell.toString().trim()
        return cells
    }

    private fun startsTable(lines: List<String>, i: Int): Boolean {
        if (i + 1 >= lines.size || '|' !in lines[i]) return false
        val next = lines[i + 1]
        return '-' in next && tableDelimiter.matches(next) && splitRow(next).size == splitRow(lines[i]).size
    }

    /** True when [lines] at [i] begins something other than paragraph text. */
    private fun startsBlock(lines: List<String>, i: Int, interrupting: Boolean): Boolean {
        val line = lines[i]
        if (headingOf(line) != null || isRule(line) || openingFence(line) != null || isQuote(line)) return true
        val item = listItemOf(line)
        if (item != null) {
            // Mid-paragraph, "2024. was a good year" is prose; only "1." opens a list.
            val number = item.groupValues[3]
            if (!interrupting || number.isEmpty() || number == "1") return true
        }
        return startsTable(lines, i)
    }

    /** [starts] receives each block's first line, or -1 if it must be read with the previous block. */
    private fun blocks(lines: List<String>, nesting: Int, starts: MutableList<Int>? = null): List<MdBlock> {
        val out = mutableListOf<MdBlock>()
        var i = 0
        while (i < lines.size) {
            val line = lines[i]
            if (line.isBlank()) { i++; continue }
            starts?.add(i)

            fun readFence(opening: MatchResult, listIndent: Int = 0) {
                val indent = listIndent + opening.groupValues[1].length
                val mark = opening.groupValues[2]
                val language = opening.groupValues[3].trim().takeWhile { !it.isWhitespace() }
                val body = mutableListOf<String>()
                i++
                while (i < lines.size) {
                    val candidate = lines[i].trim()
                    if (candidate.length >= mark.length && candidate.all { it == mark[0] }) break
                    val raw = lines[i]
                    var strip = 0
                    while (strip < indent && strip < raw.length && (raw[strip] == ' ' || raw[strip] == '\t')) strip++
                    body += raw.substring(strip)
                    i++
                }
                i++ // the closing fence, or one past the end while streaming
                out += MdBlock.Code(language, body.joinToString("\n"))
            }

            val opening = openingFence(line)
            if (opening != null) {
                readFence(opening)
                continue
            }

            val title = headingOf(line)
            if (title != null) {
                out += MdBlock.Heading(title.groupValues[1].length, inline(title.groupValues[2].trim()))
                i++
                continue
            }

            if (isRule(line)) {
                out += MdBlock.Rule
                i++
                continue
            }

            if (isQuote(line)) {
                val inner = mutableListOf<String>()
                while (i < lines.size && isQuote(lines[i])) {
                    inner += lines[i].trimStart().substring(1).removePrefix(" ")
                    i++
                }
                out += if (nesting < MAX_NESTING) MdBlock.Quote(blocks(inner, nesting + 1))
                else MdBlock.Paragraph(inline(inner.joinToString("\n")))
                continue
            }

            if (startsTable(lines, i)) {
                val header = splitRow(line)
                val alignments = splitRow(lines[i + 1]).map {
                    when {
                        it.startsWith(":") && it.endsWith(":") -> MdAlign.Center
                        it.endsWith(":") -> MdAlign.End
                        else -> MdAlign.Start
                    }
                }
                i += 2
                val rows = mutableListOf<List<List<MdInline>>>()
                // A bare ">" has no pipe. In a row, "> " starts a quote but ">=90%" and "> 200 ms" are cells.
                while (i < lines.size && '|' in lines[i] && openingFence(lines[i]) == null &&
                    listItemOf(lines[i]) == null && headingOf(lines[i]) == null && !quoteInTable.containsMatchIn(lines[i])) {
                    val cells = splitRow(lines[i])
                    rows += List(header.size) { column -> inline(cells.getOrElse(column) { "" }) }
                    i++
                }
                out += MdBlock.Table(header.map(::inline), rows, alignments)
                continue
            }

            if (listItemOf(line) != null) {
                val items = mutableListOf<Pending>()
                val indents = ArrayDeque<Int>()
                val listStart = out.size
                fun emitItems(endsWithFence: Boolean) {
                    // A sibling after a fence needs the same indentation stack when Growing restarts.
                    if (out.size > listStart) starts?.add(-1)
                    val parsed = items.map { MdListItem(it.depth, it.marker, it.checked, inline(it.text.toString())) }
                    out += MdBlock.Items(parsed, endsWithFence)
                    items.clear()
                }
                while (i < lines.size) {
                    val current = lines[i]
                    val match = listItemOf(current)?.takeUnless { isRule(current) }
                    if (match != null) {
                        if (items.isEmpty() && startsTable(lines, i)) break
                        val indent = indentOf(match.groupValues[1])
                        while (indents.isNotEmpty() && indent < indents.last()) indents.removeLast()
                        if (indents.isEmpty() || indent >= indents.last() + 2) indents.addLast(indent)
                        val raw = match.groupValues[5]
                        val checkbox = taskAt(raw, 0)
                        val content = if (checkbox == null) raw else raw.substring(checkbox.value.length)
                        val itemFence = openingFence(content)
                        items += Pending(
                            depth = indents.size - 1,
                            marker = match.groupValues[3].takeIf { it.isNotEmpty() }?.let { it + match.groupValues[4] },
                            checked = checkbox?.let { it.groupValues[1] != " " },
                            text = StringBuilder(if (itemFence == null) content.trimStart(' ', '\t') else ""),
                        )
                        if (itemFence != null) {
                            emitItems(endsWithFence = true)
                            starts?.add(-1)
                            // Only the list marker sets the continuation indent, not the checkbox.
                            readFence(itemFence, current.length - raw.length)
                        } else i++
                    } else if (current.isBlank()) {
                        // A blank line keeps the list going only when another item follows.
                        var next = i
                        while (next < lines.size && lines[next].isBlank()) next++
                        if (next < lines.size && listItemOf(lines[next]) != null && !isRule(lines[next])) i = next
                        else break
                    } else if (items.isNotEmpty() && !startsBlock(lines, i, interrupting = true)) {
                        // Wrapped or lazily continued text belongs to the item above.
                        items.last().text.append('\n').append(current.trim())
                        i++
                    } else break
                }
                if (items.isNotEmpty()) emitItems(endsWithFence = false)
                continue
            }

            val paragraph = mutableListOf(line.trim().removeSuffix("\\"))
            i++
            while (i < lines.size && lines[i].isNotBlank() && !startsBlock(lines, i, interrupting = true)) {
                paragraph += lines[i].trim().removeSuffix("\\")
                i++
            }
            out += MdBlock.Paragraph(inline(paragraph.joinToString("\n")))
        }
        return out
    }

    private class Pending(val depth: Int, val marker: String?, val checked: Boolean?, val text: StringBuilder)

    // ---- inline ---------------------------------------------------------

    private class Inline(private val s: String) {
        private fun run(at: Int, end: Int, c: Char): Int {
            var n = at
            while (n < end && s[n] == c) n++
            return n - at
        }

        /** Index of a closing backtick run of exactly [length], or -1. */
        private fun closeCode(from: Int, end: Int, length: Int): Int {
            var i = from
            val limit = minOf(end, from + MAX_SPAN * 4)
            while (i < limit) {
                if (s[i] == '`') {
                    val n = run(i, end, '`')
                    if (n == length) return i
                    i += n
                } else i++
            }
            return -1
        }

        /** Skips an escape or a code span at [i]; returns [i] when neither starts here. */
        private fun skipOpaque(i: Int, end: Int): Int = when {
            s[i] == '\\' && i + 1 < end -> i + 2
            s[i] == '`' -> {
                val n = run(i, end, '`')
                val close = closeCode(i + n, end, n)
                if (close < 0) i + n else close + n
            }
            else -> i
        }

        /** Finds where an emphasis opened at [open] with [n] delimiters closes, or -1. */
        private fun closeEmphasis(open: Int, end: Int, c: Char, n: Int): Int {
            val from = open + n
            val limit = minOf(end, from + MAX_SPAN)
            var i = from
            while (i < limit) {
                val skipped = skipOpaque(i, end)
                if (skipped != i) { i = skipped; continue }
                if (s[i] != c) { i++; continue }
                val length = run(i, end, c)
                // A run of the other width belongs to nested emphasis.
                val usable = if (n == 2) length >= 2 else length != 2
                val at = i + length - n
                if (usable && at > from && !s[i - 1].isWhitespace() &&
                    (c != '_' || at + n >= end || !s[at + n].isLetterOrDigit())) return at
                i += length
            }
            return -1
        }

        // Some chat clients escape both pairs of stars when copying Korean
        // labels. Recover only punctuation followed immediately by Hangul.
        private fun escapedLabelEnd(open: Int, end: Int): Int {
            val from = open + 4
            if (from >= end || s[from].isWhitespace()) return -1
            var i = from
            val limit = minOf(end - 4, from + MAX_SPAN)
            while (i < limit) {
                if (s[i] == '\n' || s[i] == '\r') break
                if (s.startsWith("\\*\\*", i)) {
                    return if (i > from && s[i + 4] in '가'..'힣' && labelEnd.matchesAt(s, i - 1)) i else -1
                }
                val next = skipOpaque(i, end)
                i = if (next == i) i + 1 else next
            }
            return -1
        }

        private fun closeStrike(open: Int, end: Int): Int {
            val from = open + 2
            val limit = minOf(end, from + MAX_SPAN)
            var i = from
            while (i < limit) {
                val skipped = skipOpaque(i, end)
                if (skipped != i) { i = skipped; continue }
                if (s.startsWith("~~", i) && i + 2 <= end && i > from && !s[i - 1].isWhitespace()) return i
                i++
            }
            return -1
        }

        /** Index of the bracket closing the one at [open], honouring nesting, or -1. */
        private fun closeBracket(open: Int, end: Int, left: Char, right: Char): Int {
            var depth = 0
            var i = open
            val limit = minOf(end, open + MAX_SPAN)
            while (i < limit) {
                val skipped = skipOpaque(i, end)
                if (skipped != i) { i = skipped; continue }
                when (s[i]) {
                    left -> depth++
                    right -> if (--depth == 0) return i
                }
                i++
            }
            return -1
        }

        private fun afterSpace(from: Int, end: Int): Int {
            var i = from
            while (i < end && s[i].isWhitespace()) i++
            return i
        }

        /** After '>' only whitespace, an optional title and the outer ')' may follow. */
        private fun closeAngleLink(from: Int, end: Int): Int {
            var i = afterSpace(from, end)
            if (i > from && i < end && s[i] in "\"'(") {
                val quote = if (s[i] == '(') ')' else s[i]
                i++
                while (i < end && s[i] != quote) i += if (s[i] == '\\') 2 else 1
                if (i >= end) return -1
                i = afterSpace(i + 1, end)
            }
            return if (i < end && s[i] == ')') i else -1
        }

        private fun bareUrlEnd(start: Int, end: Int): Int {
            var i = start
            // Stop at non-ASCII so a particle glued to the address ("…com에서") stays text.
            while (i < end && s[i] > ' ' && s[i] < '\u007F' && s[i] !in "<>\"`") i++
            while (i > start) {
                val last = s[i - 1]
                val unbalanced = (last == ')' && s.substring(start, i).count { it == '(' } < s.substring(start, i).count { it == ')' }) ||
                    (last == ']' && '[' !in s.substring(start, i))
                if (last in ".,;:!?'*_~" || unbalanced) i-- else break
            }
            return i
        }

        fun parse(start: Int, end: Int, depth: Int): List<MdInline> {
            val out = ArrayList<MdInline>()
            val plain = StringBuilder()
            fun flush() {
                if (plain.isNotEmpty()) {
                    out += MdInline.Text(plain.toString())
                    plain.setLength(0)
                }
            }
            val nest = depth < MAX_NESTING
            var i = start
            while (i < end) {
                val c = s[i]
                when {
                    c == '\\' && i + 1 < end && s[i + 1] in ESCAPABLE -> {
                        val close = if (nest && s.startsWith("\\*\\*", i)) escapedLabelEnd(i, end) else -1
                        if (close >= 0) {
                            flush()
                            out += MdInline.Bold(parse(i + 4, close, depth + 1))
                            i = close + 4
                        } else {
                            plain.append(s[i + 1])
                            i += 2
                        }
                    }
                    c == '`' -> {
                        val n = run(i, end, '`')
                        val close = closeCode(i + n, end, n)
                        if (close < 0) {
                            plain.append(s, i, i + n)
                            i += n
                        } else {
                            flush()
                            var code = s.substring(i + n, close).replace('\n', ' ')
                            if (code.length > 2 && code.startsWith(" ") && code.endsWith(" ") && code.isNotBlank()) {
                                code = code.substring(1, code.length - 1)
                            }
                            out += MdInline.Code(code)
                            i = close + n
                        }
                    }
                    (c == '*' || c == '_') && nest -> {
                        val length = run(i, end, c)
                        val n = if (length >= 2) 2 else 1
                        val opens = length <= 3 && i + length < end && !s[i + length].isWhitespace() &&
                            (c != '_' || i == start || !s[i - 1].isLetterOrDigit())
                        val close = if (opens) closeEmphasis(i, end, c, n) else -1
                        if (close < 0) {
                            plain.append(s, i, i + length)
                            i += length
                        } else {
                            flush()
                            val children = parse(i + n, close, depth + 1)
                            out += if (n == 2) MdInline.Bold(children) else MdInline.Italic(children)
                            i = close + n
                        }
                    }
                    c == '~' && nest && s.startsWith("~~", i) && i + 2 < end && !s[i + 2].isWhitespace() && s[i + 2] != '~' -> {
                        val close = closeStrike(i, end)
                        if (close < 0) {
                            plain.append("~~")
                            i += 2
                        } else {
                            flush()
                            out += MdInline.Strike(parse(i + 2, close, depth + 1))
                            i = close + 2
                        }
                    }
                    (c == '[' || (c == '!' && i + 1 < end && s[i + 1] == '[')) && nest -> {
                        val open = if (c == '!') i + 1 else i
                        val label = closeBracket(open, end, '[', ']')
                        val paren = label + 1
                        if (label < 0 || paren >= end || s[paren] != '(') {
                            plain.append(c)
                            i++
                            continue
                        }
                        val limit = minOf(end, paren + MAX_SPAN)
                        val from = afterSpace(paren + 1, limit)
                        val target: Int
                        val url: String
                        if (from < limit && s[from] == '<') {
                            // Parentheses inside the angle brackets are part of the address.
                            var close = from + 1
                            while (close < limit && s[close] !in "<>\r\n") close++
                            val closed = close < limit && s[close] == '>'
                            target = if (closed && close > from + 1) closeAngleLink(close + 1, limit) else -1
                            if (target < 0) {
                                // Keep a malformed or still streaming link literal, including any bare URL inside.
                                var next = if (closed) close + 1 else from + 1
                                while (next < limit && s[next] !in ")\r\n") next++
                                if (next < limit && s[next] == ')') next++
                                plain.append(s, i, next)
                                i = next
                                continue
                            }
                            url = s.substring(from + 1, close)
                        } else {
                            target = closeBracket(paren, end, '(', ')')
                            url = if (target >= 0) s.substring(paren + 1, target).trim().substringBefore(' ').substringBefore('\n') else ""
                        }
                        if (url.isEmpty()) {
                            plain.append(c)
                            i++
                        } else {
                            flush()
                            val children = parse(open + 1, label, depth + 1)
                            out += MdInline.Link(children.ifEmpty { listOf(MdInline.Text(url)) }, url)
                            i = target + 1
                        }
                    }
                    c == '<' -> {
                        val tag = if (s.startsWith("<br", i, ignoreCase = true)) lineBreakTag.find(s.substring(i, minOf(end, i + 8))) else null
                        // Without a scheme there is no autolink, so a stray "<" does not scan the rest of the text for a ">".
                        val close = if (URL_SCHEMES.any { s.startsWith(it, i + 1, ignoreCase = true) })
                            s.indexOf('>', i + 1).takeIf { it in (i + 1) until end } ?: -1 else -1
                        val address = if (close > 0) s.substring(i + 1, close) else ""
                        when {
                            tag != null -> {
                                plain.append('\n')
                                i += tag.value.length
                            }
                            address.isNotEmpty() && address.none { it.isWhitespace() } -> {
                                flush()
                                out += MdInline.Link(listOf(MdInline.Text(address)), address)
                                i = close + 1
                            }
                            else -> {
                                plain.append(c)
                                i++
                            }
                        }
                    }
                    c == 'h' && (s.startsWith("https://", i) || s.startsWith("http://", i)) &&
                        (i == start || !s[i - 1].isLetterOrDigit()) -> {
                        val stop = bareUrlEnd(i, end)
                        val url = s.substring(i, stop)
                        if (url.substringAfter("://").isEmpty()) {
                            plain.append(c)
                            i++
                        } else {
                            flush()
                            out += MdInline.Link(listOf(MdInline.Text(url)), url)
                            i = stop
                        }
                    }
                    c == '&' -> {
                        val entity = entities.entries.firstOrNull { s.startsWith(it.key, i) && i + it.key.length <= end }
                        if (entity == null) {
                            plain.append(c)
                            i++
                        } else {
                            plain.append(entity.value)
                            i += entity.key.length
                        }
                    }
                    else -> {
                        plain.append(c)
                        i++
                    }
                }
            }
            flush()
            return out
        }

        private companion object {
            const val ESCAPABLE = "\\`*_{}[]()<>#+-.!|~&\"'$%^=/:;?@,"
            val URL_SCHEMES = listOf("https://", "http://", "mailto:")
        }
    }
}
