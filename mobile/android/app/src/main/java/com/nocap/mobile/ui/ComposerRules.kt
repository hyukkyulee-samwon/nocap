package com.nocap.mobile.ui

import com.nocap.mobile.R
import com.nocap.mobile.core.Provider

internal object ComposerRules {
    fun canSteer(provider: Provider, status: String, activeTurnId: String?, supportsSteer: Boolean): Boolean =
        provider == Provider.Codex && supportsSteer && status == "running" && activeTurnId != null

    // Tap-to-send deliberately ignores IME composition: the last Hangul syllable
    // (and Gboard's current word) stays in composition until a space is typed,
    // and the text field already holds it, so it is safe to send as shown.
    fun canSubmit(text: String): Boolean = text.isNotBlank()

    // A hardware Enter during composition belongs to the IME (it commits the
    // syllable), so that path keeps the composing guard.
    fun submitOnEnter(
        isKeyDown: Boolean,
        repeatCount: Int,
        hasModifier: Boolean,
        composing: Boolean,
        softKeyboard: Boolean,
    ): Boolean = isKeyDown && repeatCount == 0 && !hasModifier && !composing && !softKeyboard

    fun slashSuggestions(text: String, commands: List<String>, limit: Int = 12): List<String> =
        SlashCommandRules.matching(text, Provider.Claude, commands).take(limit)
            .takeUnless { it.singleOrNull()?.equals(text, ignoreCase = true) == true }.orEmpty()
}

internal sealed interface ChatCommand {
    data class SideChat(val question: String) : ChatCommand
    data object Diff : ChatCommand
    data object Fork : ChatCommand
    data object Clear : ChatCommand
    data object Send : ChatCommand
}

internal object SlashCommandRules {
    private val descriptions = mapOf(
        "/btw" to R.string.slash_btw, "/compact" to R.string.slash_compact, "/plan" to R.string.slash_plan,
        "/review" to R.string.slash_review, "/diff" to R.string.slash_diff, "/fork" to R.string.slash_fork,
        "/clear" to R.string.slash_clear,
    )

    fun description(command: String) = descriptions[command.lowercase()]

    fun suggestions(text: String, provider: Provider, advertised: List<String>): List<String> =
        matching(text, provider, descriptions.keys + advertised)

    fun matching(text: String, provider: Provider, commands: Collection<String>): List<String> {
        val prefix = text.firstOrNull() ?: return emptyList()
        if (prefix != '/' && !(prefix == '$' && provider == Provider.Codex)) return emptyList()
        if (text.any(Char::isWhitespace)) return emptyList()
        val known = commands.mapNotNull { raw ->
            val token = raw.trim()
            when {
                token.isEmpty() || token.any(Char::isWhitespace) || token == "/" || token == "$" -> null
                token.startsWith('$') -> token.takeIf { provider == Provider.Codex && (prefix == '$' || text == "/") }
                token.startsWith('/') -> token
                else -> "/$token"
            }
        }.distinctBy { it.lowercase() }
        val query = text.drop(1)
        // Codex can invoke skills with '$'. Keep each suggestion's actual invocation when selected.
        val ordered = if (prefix == '$') known.sortedByDescending { it.startsWith('$') } else known
        val (starts, rest) = ordered.partition { it.substring(1).startsWith(query, ignoreCase = true) }
        return starts + rest.filter { it.contains(query, ignoreCase = true) }
    }

    fun dispatch(draft: String): ChatCommand {
        if (!draft.startsWith('/')) return ChatCommand.Send
        val name = draft.takeWhile { !it.isWhitespace() }
        val args = draft.drop(name.length).trim()
        if (name.equals("/btw", ignoreCase = true)) return ChatCommand.SideChat(args)
        if (args.isNotEmpty()) return ChatCommand.Send
        return when (name.lowercase()) {
            "/diff" -> ChatCommand.Diff
            "/fork" -> ChatCommand.Fork
            "/clear" -> ChatCommand.Clear
            else -> ChatCommand.Send
        }
    }

    /** Completing a command leaves a space for arguments. Omit it when sending just the command. */
    fun promptForSend(draft: String): String {
        if (!draft.startsWith('/') && !draft.startsWith('$')) return draft
        val token = draft.trimEnd()
        return if (token.none(Char::isWhitespace)) token else draft
    }
}
