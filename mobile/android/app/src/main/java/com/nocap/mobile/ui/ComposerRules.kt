package com.nocap.mobile.ui

import com.nocap.mobile.core.Provider

internal object ComposerRules {
    fun canSteer(provider: Provider, status: String, activeTurnId: String?, supportsSteer: Boolean): Boolean =
        provider == Provider.Codex && supportsSteer && status == "running" && activeTurnId != null

    fun canSubmit(text: String, composing: Boolean): Boolean = text.isNotBlank() && !composing

    fun submitOnEnter(
        isKeyDown: Boolean,
        repeatCount: Int,
        hasModifier: Boolean,
        composing: Boolean,
        softKeyboard: Boolean,
    ): Boolean = isKeyDown && repeatCount == 0 && !hasModifier && !composing && !softKeyboard
}
