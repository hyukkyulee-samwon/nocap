package com.nocap.mobile.ui

import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.nocap.mobile.core.Provider
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.pow
import kotlin.math.sin

/** How a transcript draws reasoning, tool and command steps. */
internal enum class StepStyle {
    /** ChatGPT / Codex: a muted inline "Thought" row and monospace `Ran` / `Edited` blocks. */
    Inline,

    /** Claude Code: a dot, `Tool(argument)`, and an elbow connector to the result. */
    Tree,

    /** Antigravity: outlined step cards with a pulse dot. */
    Card,
}

/**
 * The look of an open chat. Every provider shares one calm workspace palette,
 * matching the Mac; a provider shows only in its micro-accents ([accent],
 * [accentInk], [send], [action], [pulse]), its emblem and its step rows.
 */
@Immutable
internal data class ProviderChatSkin(
    val provider: Provider,
    val dark: Boolean,
    // Canvas and top bar
    val canvas: Color,
    val topBar: Color,
    val divider: Color,
    val ink: Color,
    val inkMuted: Color,
    /** The brand fill: emblem, dots, caret. Not for small text. */
    val accent: Color,
    /** The brand colour adjusted to stay readable as small text on [canvas]. */
    val accentInk: Color,
    val link: Color,
    // The user's message
    val userBubble: Color,
    /** Null draws no border. */
    val userBubbleBorder: Color?,
    val userInk: Color,
    val userShape: Shape,
    val userAlignEnd: Boolean,
    val userMaxWidth: Dp,
    /** Draws a prompt chevron in front of the user's turn. Off in the unified workspace. */
    val userPrompt: Boolean,
    // Steps and cards
    val stepStyle: StepStyle,
    val card: Color,
    val cardBorder: Color,
    val cardShape: Shape,
    val pulse: Color,
    val success: Color,
    // Code
    val code: Color,
    val codeHeader: Color,
    val codeInk: Color,
    val codeMuted: Color,
    val codeBorder: Color,
    val inlineCode: Color,
    val inlineCodeInk: Color,
    val quoteBar: Color,
    // Composer
    val composer: Color,
    val composerBorder: Color,
    val composerFocusedBorder: Color,
    val composerShape: Shape,
    val composerElevation: Dp,
    val send: Color,
    val onSend: Color,
    val sendShape: Shape,
    /** Fill and label of buttons that carry words, such as Allow. Deeper than [send] where white text on it would be faint. */
    val action: Color,
    val onAction: Color,
    val chip: Color,
    val chipBorder: Color,
    val chipShape: Shape,
    val buttonShape: Shape,
    /** Container of bottom sheets and dialogs opened from the chat. */
    val sheet: Color,
    // Type
    val titleFont: FontFamily,
    /** Applied to Latin runs of prose only; Hangul and CJK keep the system sans. Null leaves prose alone. */
    val latinFont: FontFamily?,
    val prose: TextStyle,
)

/** The skin of the chat on screen, or null on neutral screens. Leaf composables read it to tint code, quotes and links. */
internal val LocalChatSkin = staticCompositionLocalOf<ProviderChatSkin?> { null }

private val Terracotta = Color(0xFFD97757)
private val TerracottaDark = Color(0xFFE5896B)
private val GeminiBlue = Color(0xFF2563EB)
private val GeminiBlueDark = Color(0xFF60A5FA)
private val MonoInk = Color(0xFF111318)
private val MonoPaper = Color(0xFFF4F5F7)

/**
 * The four Herdr inbox states, the same on both themes and on the Mac. Use for
 * dots, rails and tinted pills; [ink] gives the tone that stays readable as text.
 */
internal object StatusColors {
    val NeedsYou = Color(0xFFF59E0B)
    val Working = Color(0xFF3B82F6)
    val Done = Color(0xFF10B981)
    val Idle = Color(0xFF71717A)

    fun of(status: AgentInboxStatus): Color = when (status) {
        AgentInboxStatus.NeedsYou -> NeedsYou
        AgentInboxStatus.Working -> Working
        AgentInboxStatus.DoneUnread -> Done
        AgentInboxStatus.Idle -> Idle
    }

    /** The state colour deepened or lifted until it clears WCAG AA as small text on the workspace canvas. */
    fun ink(status: AgentInboxStatus, dark: Boolean): Color = when (status) {
        AgentInboxStatus.NeedsYou -> if (dark) Color(0xFFFBBF24) else Color(0xFFB45309)
        AgentInboxStatus.Working -> if (dark) Color(0xFF60A5FA) else Color(0xFF2563EB)
        AgentInboxStatus.DoneUnread -> if (dark) Color(0xFF34D399) else Color(0xFF047857)
        AgentInboxStatus.Idle -> if (dark) Color(0xFF939AA8) else Color(0xFF646B7A)
    }
}

/** The micro-accents that are all a provider changes on the shared workspace. */
private class ProviderAccent(
    val accent: Color, val accentInk: Color, val link: Color,
    val send: Color, val onSend: Color, val action: Color, val onAction: Color,
    val stepStyle: StepStyle,
)

private fun providerAccent(provider: Provider, dark: Boolean): ProviderAccent = when (provider) {
    // Codex: monochrome. Links take a quiet blue, since ink-coloured links read as plain text.
    Provider.Codex -> {
        val mono = if (dark) MonoPaper else MonoInk
        val onMono = if (dark) MonoInk else Color.White
        ProviderAccent(mono, mono, if (dark) GeminiBlueDark else GeminiBlue, mono, onMono, mono, onMono, StepStyle.Inline)
    }
    // Claude: terracotta. White on terracotta is too faint for small text, so light deepens the ink and the labelled fill.
    Provider.Claude -> {
        val accent = if (dark) TerracottaDark else Terracotta
        val ink = if (dark) TerracottaDark else Color(0xFFA8502F)
        ProviderAccent(accent, ink, ink, accent, if (dark) MonoInk else Color.White,
            if (dark) TerracottaDark else Color(0xFFB85632), if (dark) MonoInk else Color.White, StepStyle.Tree)
    }
    // Antigravity: Gemini blue.
    Provider.Antigravity -> {
        val accent = if (dark) GeminiBlueDark else GeminiBlue
        val on = if (dark) Color(0xFF0C0D10) else Color.White
        ProviderAccent(accent, accent, accent, accent, on, accent, on, StepStyle.Card)
    }
}

/**
 * One workspace for every provider: OLED Pro in the dark, Clean Pro in the
 * light. Canvas, cards, bubble, composer, shapes and type are identical across
 * providers; only the [ProviderAccent] differs.
 */
internal fun providerChatSkin(provider: Provider, dark: Boolean): ProviderChatSkin {
    val tint = providerAccent(provider, dark)
    val canvas = if (dark) Color(0xFF0C0D10) else Color.White
    val card = if (dark) Color(0xFF14171F) else Color(0xFFF7F8FA)
    val bubble = if (dark) Color(0xFF1C202B) else Color(0xFFF1F3F7)
    val border = if (dark) Color(0xFF232734) else Color(0xFFE5E7EB)
    val ink = if (dark) Color(0xFFF2F4F8) else Color(0xFF111318)
    val inkMuted = if (dark) Color(0xFF939AA8) else Color(0xFF646B7A)
    return ProviderChatSkin(
        provider = provider, dark = dark,
        canvas = canvas,
        topBar = if (dark) Color(0xFF111318) else Color.White,
        divider = border,
        ink = ink, inkMuted = inkMuted,
        accent = tint.accent, accentInk = tint.accentInk, link = tint.link,
        userBubble = bubble, userBubbleBorder = null, userInk = ink,
        userShape = RoundedCornerShape(18.dp),
        userAlignEnd = true, userMaxWidth = 320.dp, userPrompt = false,
        stepStyle = tint.stepStyle,
        card = card, cardBorder = border,
        cardShape = RoundedCornerShape(12.dp),
        pulse = tint.accent,
        success = if (dark) Color(0xFF34D399) else Color(0xFF047857),
        code = if (dark) Color(0xFF0F1115) else card,
        codeHeader = if (dark) Color(0xFF171A22) else bubble,
        codeInk = ink, codeMuted = inkMuted, codeBorder = border,
        inlineCode = bubble, inlineCodeInk = ink,
        quoteBar = if (dark) Color(0xFF2F3545) else Color(0xFFD5D9E0),
        composer = if (dark) card else Color.White,
        composerBorder = border,
        composerFocusedBorder = if (dark) Color(0xFF3A4052) else Color(0xFFC5CAD3),
        composerShape = RoundedCornerShape(20.dp),
        composerElevation = 0.dp,
        send = tint.send, onSend = tint.onSend,
        sendShape = CircleShape,
        action = tint.action, onAction = tint.onAction,
        chip = bubble, chipBorder = border,
        chipShape = RoundedCornerShape(8.dp), buttonShape = RoundedCornerShape(10.dp),
        sheet = if (dark) card else Color.White,
        titleFont = FontFamily.SansSerif, latinFont = null,
        prose = TextStyle(fontSize = 15.sp, lineHeight = 23.sp),
    )
}

/**
 * The Material roles a chat uses, taken from the skin. Buttons, chips, sheets,
 * dividers and text fields inside the chat then follow the provider without each
 * call site naming a colour. Error roles stay on [base].
 */
internal fun ProviderChatSkin.colorScheme(base: ColorScheme): ColorScheme = base.copy(
    primary = action, onPrimary = onAction,
    primaryContainer = chip, onPrimaryContainer = ink,
    inversePrimary = onAction,
    secondary = inkMuted, onSecondary = canvas,
    secondaryContainer = chip, onSecondaryContainer = ink,
    tertiary = accentInk, onTertiary = canvas,
    tertiaryContainer = chip, onTertiaryContainer = ink,
    background = canvas, onBackground = ink,
    surface = card, onSurface = ink,
    surfaceVariant = chip, onSurfaceVariant = inkMuted,
    surfaceTint = ink,
    inverseSurface = ink, inverseOnSurface = canvas,
    outline = inkMuted, outlineVariant = divider,
    surfaceBright = composer, surfaceDim = canvas,
    surfaceContainerLowest = composer, surfaceContainerLow = sheet,
    surfaceContainer = sheet, surfaceContainerHigh = chip,
    surfaceContainerHighest = chipBorder,
)

private fun channel(value: Float): Double =
    if (value <= .04045f) value / 12.92 else ((value + .055) / 1.055).pow(2.4)

/** WCAG relative luminance of an opaque sRGB colour. */
internal fun relativeLuminance(color: Color): Double =
    .2126 * channel(color.red) + .7152 * channel(color.green) + .0722 * channel(color.blue)

/** WCAG contrast ratio, from 1 (identical) to 21 (black on white). */
internal fun contrastRatio(a: Color, b: Color): Double {
    val first = relativeLuminance(a)
    val second = relativeLuminance(b)
    return (maxOf(first, second) + .05) / (minOf(first, second) + .05)
}

/**
 * The provider's mark, drawn rather than shipped as an asset: a monochrome knot
 * in a disc for Codex, a terracotta 8-ray spark for Claude, a blue-to-violet
 * four-point spark for Antigravity.
 */
@Composable
internal fun ProviderEmblem(provider: Provider, modifier: Modifier = Modifier, size: Dp = 20.dp, dark: Boolean = isSystemInDarkTheme()) {
    val disc = if (dark) MonoPaper else MonoInk
    val knot = if (dark) MonoInk else Color.White
    Canvas(modifier.size(size)) {
        when (provider) {
            Provider.Codex -> codexKnot(disc, knot)
            Provider.Claude -> claudeSpark(if (dark) TerracottaDark else Terracotta)
            Provider.Antigravity -> antigravitySpark()
        }
    }
}

// Six strokes, each a side of a hexagon run past its corner, read as an interlocked knot.
private fun DrawScope.codexKnot(disc: Color, knot: Color) {
    val radius = size.minDimension / 2
    drawCircle(disc, radius)
    val apothem = radius * .33f
    for (turn in 0 until 6) rotate(turn * 60f) {
        drawLine(knot, Offset(center.x - radius * .19f, center.y - apothem), Offset(center.x + radius * .57f, center.y - apothem),
            strokeWidth = radius * .13f, cap = StrokeCap.Round)
    }
}

private val sparkLengths = floatArrayOf(1f, .84f, .96f, .82f, 1f, .86f, .94f, .82f)
private val sparkTilts = floatArrayOf(0f, 4f, -3f, 3f, 0f, -4f, 3f, -3f)

// Eight rays of slightly uneven length and angle, narrow at the hub and blunt at the tip.
private fun DrawScope.claudeSpark(color: Color) {
    val radius = size.minDimension / 2
    for (ray in 0 until 8) rotate(ray * 45f + sparkTilts[ray]) {
        val tip = radius * sparkLengths[ray]
        val path = Path().apply {
            moveTo(center.x - radius * .05f, center.y)
            lineTo(center.x - radius * .12f, center.y - tip + radius * .05f)
            lineTo(center.x - radius * .04f, center.y - tip)
            lineTo(center.x + radius * .08f, center.y - tip + radius * .02f)
            lineTo(center.x + radius * .05f, center.y)
            close()
        }
        drawPath(path, color)
    }
    drawCircle(color, radius * .14f)
}

// A four-point spark with concave sides, filled blue to violet.
private fun DrawScope.antigravitySpark() {
    val radius = size.minDimension / 2
    val pinch = radius * .2f
    val path = Path().apply {
        moveTo(center.x, center.y - radius)
        for (corner in 1..4) {
            val angle = corner * PI / 2 - PI / 2
            val middle = angle - PI / 4
            quadraticTo(
                center.x + (pinch * cos(middle)).toFloat(), center.y + (pinch * sin(middle)).toFloat(),
                center.x + (radius * cos(angle)).toFloat(), center.y + (radius * sin(angle)).toFloat(),
            )
        }
        close()
    }
    drawPath(path, Brush.linearGradient(listOf(Color(0xFF4285F4), Color(0xFF7B61FF)), Offset.Zero, Offset(size.width, size.height)))
}

/** A status dot. While [active] a ring swells out of it and fades. */
@Composable
internal fun PulseDot(color: Color, active: Boolean, modifier: Modifier = Modifier) {
    if (!active) {
        Canvas(modifier.size(14.dp)) { drawCircle(color, 3.5.dp.toPx()) }
        return
    }
    val phase by rememberInfiniteTransition(label = "pulse").animateFloat(0f, 1f,
        infiniteRepeatable(tween(1300, easing = LinearEasing), RepeatMode.Restart), label = "pulse")
    Canvas(modifier.size(14.dp)) {
        val core = 3.5.dp.toPx()
        drawCircle(color.copy(alpha = (1f - phase) * .45f), core + phase * core)
        drawCircle(color, core)
    }
}

/** The prompt chevron in front of the user's turn. Drawn, because few system fonts carry the glyph. */
@Composable
internal fun PromptChevron(color: Color, modifier: Modifier = Modifier) {
    Canvas(modifier.size(10.dp, 14.dp)) {
        val path = Path().apply {
            moveTo(size.width * .22f, size.height * .2f)
            lineTo(size.width * .78f, size.height * .5f)
            lineTo(size.width * .22f, size.height * .8f)
        }
        drawPath(path, color, style = Stroke(2.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}

/** The elbow that hangs a tool's result under its call, as in Claude Code. */
@Composable
internal fun TreeElbow(color: Color, modifier: Modifier = Modifier) {
    Canvas(modifier.size(12.dp, 16.dp)) {
        val path = Path().apply {
            moveTo(size.width * .25f, 0f)
            lineTo(size.width * .25f, size.height * .55f)
            lineTo(size.width, size.height * .55f)
        }
        drawPath(path, color, style = Stroke(1.25.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}
