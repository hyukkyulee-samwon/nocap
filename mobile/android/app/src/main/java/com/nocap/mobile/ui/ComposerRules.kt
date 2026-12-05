package com.nocap.mobile.ui

import com.nocap.mobile.core.Provider

internal object ComposerRules {
    private val slashToken = Regex("^/\\S*$")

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

    /** Commands to suggest while the whole draft is a single `/token`; empty otherwise. */
    fun slashSuggestions(text: String, commands: List<String>, limit: Int = 12): List<String> {
        if (!slashToken.matches(text)) return emptyList()
        val query = text.drop(1)
        val known = commands.map { "/" + it.trim().trimStart('/') }.filter { it.length > 1 }.distinct()
        val starts = known.filter { it.startsWith(text, ignoreCase = true) }
        val contains = known.filter { it !in starts && query.isNotEmpty() && it.contains(query, ignoreCase = true) }
        // An exact match needs no suggestion once it is the only one left.
        return (starts + contains).take(limit).takeUnless { it.size == 1 && it[0].equals(text, ignoreCase = true) }.orEmpty()
    }
}
