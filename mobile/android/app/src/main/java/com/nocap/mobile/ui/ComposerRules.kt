package com.nocap.mobile.ui

internal object ComposerRules {
    fun submitOnEnter(
        isKeyDown: Boolean,
        repeatCount: Int,
        hasModifier: Boolean,
        composing: Boolean,
        softKeyboard: Boolean,
    ): Boolean = isKeyDown && repeatCount == 0 && !hasModifier && !composing && !softKeyboard
}
