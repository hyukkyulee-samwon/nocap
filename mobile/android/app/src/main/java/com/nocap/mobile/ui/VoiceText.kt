package com.nocap.mobile.ui

import com.nocap.mobile.core.ChatItem

internal object VoiceText {
    private const val maxLength = 3500
    private val tags = Regex("""</?[A-Za-z][\w:-]*(?:\s+[^<>]*)?\s*/?>""")
    private val urls = Regex("""(?i)<?(?:https?|file)://[^\s<>"`|]+>?""")
    private val spaces = Regex("""[\s\p{Z}]+""")
    private val beforePunctuation = Regex(""" +(?=[.,!?。！？])""")
    private val sentenceEnd = Regex("""[.!?。！？]+(?:["'”’)]*)(?=\s|$)""")
    private val completed = setOf(null, "", "completed", "done", "success")

    fun containsHangul(text: String): Boolean =
        text.any { it in '\uAC00'..'\uD7A3' || it in '\u3131'..'\u318E' }

    fun forSpeech(markdown: String, koreanCue: Boolean = containsHangul(markdown)): String =
        forSpeech(markdown, if (koreanCue) "코드 블록 생략." else "Code block omitted.")

    fun forSpeech(markdown: String, codeCue: String): String {
        fun spoken(block: MdBlock): String = when (block) {
            is MdBlock.Heading -> block.content.plainText()
            is MdBlock.Paragraph -> block.content.plainText()
            is MdBlock.Items -> block.items.joinToString(" ") { it.content.plainText() }
            is MdBlock.Quote -> block.blocks.joinToString(" ", transform = ::spoken)
            is MdBlock.Table -> (listOf(block.header) + block.rows).joinToString(" ") { row ->
                row.joinToString(" ") { it.plainText() }
            }
            is MdBlock.Code -> codeCue
            MdBlock.Rule -> ""
        }
        val prose = Markdown.parse(markdown).joinToString(" ", transform = ::spoken)
        val cleaned = urls.replace(tags.replace(prose, " ")) { match ->
            // Keep sentence punctuation following a bare URL.
            match.value.takeLastWhile { it in ".,!?" }
        }.replace('|', ' ').replace(spaces, " ").replace(beforePunctuation, "").trim()
        if (cleaned.length <= maxLength) return cleaned

        val end = sentenceEnd.findAll(cleaned.substring(0, maxLength + 1))
            .lastOrNull { it.range.last < maxLength }?.range?.last
        if (end != null) return cleaned.substring(0, end + 1)
        val prefix = cleaned.take(maxLength - 1)
        val wordEnd = prefix.lastIndexOf(' ')
        return (if (wordEnd > 0) prefix.take(wordEnd) else prefix.trimEnd(Char::isHighSurrogate)) + "…"
    }

    fun mergeTranscript(prefix: String, spoken: String): String {
        val words = spoken.trim()
        return when {
            words.isEmpty() -> prefix
            prefix.isBlank() -> words
            prefix.last().isWhitespace() -> prefix + words
            else -> "$prefix $words"
        }
    }

    /** Names a general recognizer tends to mishear in a coding chat, most useful first. */
    private val defaultBiasTerms = listOf(
        "Codex", "Claude", "Opus", "Fable", "Sonnet", "Haiku", "Antigravity", "Gemini", "Neon", "Carbon", "Hydrogen",
        "Tailscale", "Git", "Worktree", "Rust", "Kotlin", "Compose", "TypeScript", "Python", "Swift", "Android", "Docker",
        "API", "CLI", "PR", "commit", "branch", "build", "test", "debug", "deploy", "refactor", "prompt", "token",
        "JSON", "HTTPS", "ADB", "UI", "UX", "nocap",
    )

    /**
     * Phrases handed to the recognizer as biasing hints. The caller's [extra] hints (the open
     * provider and its models) come first so they survive the [maxCount] cap; a term that
     * differs only in case is kept once, in the spelling seen first.
     */
    fun buildBiasingStrings(extra: List<String> = emptyList(), maxCount: Int = 50): List<String> {
        if (maxCount <= 0) return emptyList()
        val seen = HashSet<String>()
        val terms = ArrayList<String>()
        for (candidate in extra.asSequence() + defaultBiasTerms) {
            val term = candidate.trim()
            if (term.isEmpty() || !seen.add(term.lowercase())) continue
            terms += term
            if (terms.size == maxCount) break
        }
        return terms
    }

    fun isAssistantMessage(item: ChatItem): Boolean = item.kind == "message" && item.role == "assistant"

    fun isCompletedReply(item: ChatItem): Boolean =
        isAssistantMessage(item) && item.text.isNotBlank() && item.status?.lowercase() in completed

    fun latestCompletedReply(items: List<ChatItem>, turnId: String?): ChatItem? =
        items.lastOrNull { (turnId == null || it.turnId == turnId) && isCompletedReply(it) }
}

/** One tracker per open thread. The idle summary and final transcript can arrive in either order. */
internal class VoiceReplyTracker {
    private data class SteerBoundary(val turnId: String, val priorReplyIds: Set<String>)

    private var wasRunning = false
    private var awaitingReply = false
    private var turnId: String? = null
    private var previousReply: Pair<String, String>? = null
    private var steer: SteerBoundary? = null

    /** The turn ID doesn't change on steer, and not every provider echoes the steering prompt. */
    fun noteSteer(activeTurnId: String, items: List<ChatItem>) {
        steer = SteerBoundary(activeTurnId, items.asSequence()
            .filter { it.turnId == activeTurnId && VoiceText.isAssistantMessage(it) }
            .map { it.id }.toSet())
        turnId = activeTurnId
        wasRunning = true
    }

    fun update(status: String, activeTurnId: String?, items: List<ChatItem>?, enabled: Boolean, paused: Boolean = false): ChatItem? {
        if (activeTurnId != null || status == "running" || status == "needs_approval" || status == "stopping") {
            if (!wasRunning || activeTurnId != null) turnId = activeTurnId
            if (steer?.turnId != turnId) steer = null
            if (turnId == null && !wasRunning) {
                previousReply = items?.let { VoiceText.latestCompletedReply(it, null) }?.let { it.id to it.text } ?: previousReply
            }
            wasRunning = true
            awaitingReply = false
            return null
        }
        if (wasRunning) awaitingReply = true
        wasRunning = false
        if (!enabled || status != "idle") awaitingReply = false
        if (items == null) return null
        if (!awaitingReply) {
            steer = null
            previousReply = VoiceText.latestCompletedReply(items, null)?.let { it.id to it.text }
            return null
        }

        // An echoed user message also marks a steer from another client. For a turn with no ID,
        // use the last observed reply as a baseline instead of reading history.
        val turnItems = if (turnId == null) items else items.filter { it.turnId == turnId }
        val lastPrompt = turnItems.indexOfLast { it.kind == "message" && it.role == "user" }
        val afterPrompt = turnItems.subList(lastPrompt + 1, turnItems.size)
        val reply = afterPrompt.lastOrNull(VoiceText::isAssistantMessage) ?: return null
        // Don't fall back to a previously completed message while the new final one is streaming.
        if (!VoiceText.isCompletedReply(reply) || paused) return null
        if (steer?.priorReplyIds?.contains(reply.id) == true ||
            (turnId == null && previousReply == (reply.id to reply.text))) return null
        awaitingReply = false
        steer = null
        previousReply = reply.id to reply.text
        return reply
    }
}
