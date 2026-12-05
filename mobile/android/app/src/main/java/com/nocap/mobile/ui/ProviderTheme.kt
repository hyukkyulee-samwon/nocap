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
 * Everything that makes a chat look like its provider's own app. One skin is
 * active while a thread is open; the home screen and the drawer stay on the
 * neutral zinc theme.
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
    /** Claude marks the user's turn with a prompt chevron, as Claude Code does. */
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
private val GoogleBlue = Color(0xFF1A73E8)

internal fun providerChatSkin(provider: Provider, dark: Boolean): ProviderChatSkin = when (provider) {
    Provider.Codex -> codexSkin(dark)
    Provider.Claude -> claudeSkin(dark)
    Provider.Antigravity -> antigravitySkin(dark)
}

// ChatGPT: white or charcoal, monochrome, pill shapes.
private fun codexSkin(dark: Boolean): ProviderChatSkin {
    val ink = if (dark) Color(0xFFECECEC) else Color(0xFF0D0D0D)
    val canvas = if (dark) Color(0xFF212121) else Color.White
    return ProviderChatSkin(
        provider = Provider.Codex, dark = dark,
        canvas = canvas, topBar = canvas,
        divider = if (dark) Color(0xFF303030) else Color(0xFFEBEBEB),
        ink = ink,
        inkMuted = if (dark) Color(0xFFB4B4B4) else Color(0xFF5D5D5D),
        accent = ink, accentInk = ink,
        link = if (dark) Color(0xFF7AB7FF) else Color(0xFF2563EB),
        userBubble = if (dark) Color(0xFF2F2F2F) else Color(0xFFF4F4F4),
        userBubbleBorder = null,
        userInk = ink,
        userShape = RoundedCornerShape(22.dp),
        userAlignEnd = true, userMaxWidth = 300.dp, userPrompt = false,
        stepStyle = StepStyle.Inline,
        card = if (dark) Color(0xFF2A2A2A) else Color(0xFFF9F9F9),
        cardBorder = if (dark) Color(0xFF383838) else Color(0xFFEBEBEB),
        cardShape = RoundedCornerShape(12.dp),
        pulse = ink,
        success = if (dark) Color(0xFF34D399) else Color(0xFF047857),
        // Code and command blocks are near-black on both themes.
        code = Color(0xFF171717), codeHeader = Color(0xFF262626),
        codeInk = Color(0xFFECECEC), codeMuted = Color(0xFFA3A3A3),
        codeBorder = if (dark) Color(0xFF303030) else Color(0xFF171717),
        inlineCode = if (dark) Color(0xFF3A3A3A) else Color(0xFFECECEC),
        inlineCodeInk = ink,
        quoteBar = if (dark) Color(0xFF4A4A4A) else Color(0xFFD9D9D9),
        composer = if (dark) Color(0xFF303030) else Color.White,
        composerBorder = if (dark) Color(0xFF424242) else Color(0xFFDFDFDF),
        composerFocusedBorder = if (dark) Color(0xFF5E5E5E) else Color(0xFFBDBDBD),
        composerShape = RoundedCornerShape(26.dp),
        composerElevation = 3.dp,
        send = if (dark) Color.White else Color(0xFF0D0D0D),
        onSend = if (dark) Color(0xFF0D0D0D) else Color.White,
        sendShape = CircleShape,
        action = if (dark) Color.White else Color(0xFF0D0D0D),
        onAction = if (dark) Color(0xFF0D0D0D) else Color.White,
        chip = if (dark) Color(0xFF3A3A3A) else Color(0xFFF4F4F4),
        chipBorder = if (dark) Color(0xFF4A4A4A) else Color(0xFFE5E5E5),
        chipShape = CircleShape, buttonShape = CircleShape,
        sheet = if (dark) Color(0xFF2F2F2F) else Color.White,
        titleFont = FontFamily.SansSerif, latinFont = null,
        prose = TextStyle(fontSize = 16.sp, lineHeight = 26.sp),
    )
}

// Claude: warm cream or espresso, terracotta, serif.
private fun claudeSkin(dark: Boolean): ProviderChatSkin {
    val ink = if (dark) Color(0xFFF3F1EA) else Color(0xFF1F1E1C)
    val canvas = if (dark) Color(0xFF262624) else Color(0xFFFAF9F5)
    val accentInk = if (dark) Color(0xFFE8997A) else Color(0xFFA8502F)
    return ProviderChatSkin(
        provider = Provider.Claude, dark = dark,
        canvas = canvas, topBar = canvas,
        divider = if (dark) Color(0xFF393834) else Color(0xFFE8E4D9),
        ink = ink,
        inkMuted = if (dark) Color(0xFFA6A39A) else Color(0xFF6B6A63),
        accent = Terracotta, accentInk = accentInk, link = accentInk,
        userBubble = if (dark) Color(0xFF1E1E1C) else Color(0xFFF0EEE6),
        userBubbleBorder = if (dark) Color(0xFF383733) else Color(0xFFE4E0D4),
        userInk = ink,
        userShape = RoundedCornerShape(16.dp),
        userAlignEnd = false, userMaxWidth = 340.dp, userPrompt = true,
        stepStyle = StepStyle.Tree,
        card = if (dark) Color(0xFF2E2D2A) else Color(0xFFF4F1E8),
        cardBorder = if (dark) Color(0xFF3B3A36) else Color(0xFFE8E4D9),
        cardShape = RoundedCornerShape(10.dp),
        pulse = Terracotta,
        success = if (dark) Color(0xFF4EBA65) else Color(0xFF2C7A39),
        code = if (dark) Color(0xFF1F1E1D) else Color.White,
        codeHeader = if (dark) Color(0xFF2C2B28) else Color(0xFFF0EEE6),
        codeInk = ink,
        codeMuted = if (dark) Color(0xFFA6A39A) else Color(0xFF6B6A63),
        codeBorder = if (dark) Color(0xFF383733) else Color(0xFFE4E0D4),
        inlineCode = if (dark) Color(0xFF34332F) else Color(0xFFEFEBE0),
        // Claude sets inline code in a warm red-brown.
        inlineCodeInk = accentInk,
        quoteBar = if (dark) Color(0xFF524F47) else Color(0xFFD1CCBD),
        composer = if (dark) Color(0xFF30302E) else Color.White,
        composerBorder = if (dark) Color(0xFF45443E) else Color(0xFFDDD8CA),
        composerFocusedBorder = if (dark) Color(0xFF605E55) else Color(0xFFC3BCA8),
        composerShape = RoundedCornerShape(20.dp),
        composerElevation = 1.dp,
        send = Terracotta, onSend = Color.White,
        sendShape = RoundedCornerShape(12.dp),
        // White on terracotta is too faint for a label, so light deepens the fill and dark darkens the text.
        action = if (dark) Terracotta else Color(0xFFB85632),
        onAction = if (dark) Color(0xFF1F1E1C) else Color.White,
        chip = if (dark) Color(0xFF3A3A37) else Color(0xFFF5F4EE),
        chipBorder = if (dark) Color(0xFF4A4943) else Color(0xFFE4E0D4),
        chipShape = RoundedCornerShape(9.dp), buttonShape = RoundedCornerShape(12.dp),
        sheet = if (dark) Color(0xFF30302E) else Color(0xFFFAF9F5),
        titleFont = FontFamily.Serif, latinFont = FontFamily.Serif,
        prose = TextStyle(fontSize = 16.5.sp, lineHeight = 27.sp),
    )
}

// Antigravity: cool blue-white or deep navy, Google Blue, outlined cards.
private fun antigravitySkin(dark: Boolean): ProviderChatSkin {
    val ink = if (dark) Color(0xFFE3E8F0) else Color(0xFF1B1F26)
    val canvas = if (dark) Color(0xFF13161C) else Color(0xFFF8FAFD)
    val accentInk = if (dark) Color(0xFF8AB4F8) else Color(0xFF1967D2)
    val border = if (dark) Color(0xFF2A3344) else Color(0xFFDFE6F2)
    return ProviderChatSkin(
        provider = Provider.Antigravity, dark = dark,
        canvas = canvas, topBar = canvas,
        divider = if (dark) Color(0xFF252D3D) else Color(0xFFE1E8F4),
        ink = ink,
        inkMuted = if (dark) Color(0xFF9AA6B8) else Color(0xFF5A6474),
        accent = if (dark) Color(0xFF4C8DF6) else GoogleBlue,
        accentInk = accentInk, link = accentInk,
        userBubble = if (dark) Color(0xFF1E2B45) else Color(0xFFE8F0FE),
        userBubbleBorder = if (dark) Color(0xFF2D4066) else Color(0xFFD2E3FC),
        userInk = if (dark) Color(0xFFE2ECFF) else Color(0xFF17305A),
        userShape = RoundedCornerShape(topStart = 20.dp, topEnd = 6.dp, bottomEnd = 20.dp, bottomStart = 20.dp),
        userAlignEnd = true, userMaxWidth = 320.dp, userPrompt = false,
        stepStyle = StepStyle.Card,
        card = if (dark) Color(0xFF1A202B) else Color.White,
        cardBorder = border,
        cardShape = RoundedCornerShape(12.dp),
        pulse = if (dark) Color(0xFF669DF6) else GoogleBlue,
        success = if (dark) Color(0xFF81C995) else Color(0xFF188038),
        code = if (dark) Color(0xFF0F1218) else Color(0xFFF0F4FA),
        codeHeader = if (dark) Color(0xFF1A202B) else Color(0xFFE4EBF6),
        codeInk = ink,
        codeMuted = if (dark) Color(0xFF9AA6B8) else Color(0xFF5A6474),
        codeBorder = border,
        inlineCode = if (dark) Color(0xFF252D3D) else Color(0xFFE4EBF6),
        inlineCodeInk = ink,
        quoteBar = if (dark) Color(0xFF34435E) else Color(0xFFC2D3EE),
        composer = if (dark) Color(0xFF1C222E) else Color.White,
        composerBorder = if (dark) Color(0xFF2E3A50) else Color(0xFFCFDDF2),
        composerFocusedBorder = if (dark) Color(0xFF669DF6) else GoogleBlue,
        composerShape = RoundedCornerShape(22.dp),
        composerElevation = 0.dp,
        send = if (dark) Color(0xFF4C8DF6) else GoogleBlue,
        onSend = Color.White,
        sendShape = CircleShape,
        action = if (dark) Color(0xFF8AB4F8) else GoogleBlue,
        onAction = if (dark) Color(0xFF062E6F) else Color.White,
        chip = if (dark) Color(0xFF252D3D) else Color(0xFFF1F5FB),
        chipBorder = if (dark) Color(0xFF2E3A50) else border,
        chipShape = RoundedCornerShape(8.dp), buttonShape = CircleShape,
        sheet = if (dark) Color(0xFF1C222E) else canvas,
        titleFont = FontFamily.SansSerif, latinFont = null,
        prose = TextStyle(fontSize = 16.sp, lineHeight = 25.sp, letterSpacing = .1.sp),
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
    val disc = if (dark) Color(0xFFECECEC) else Color(0xFF0D0D0D)
    val knot = if (dark) Color(0xFF212121) else Color.White
    Canvas(modifier.size(size)) {
        when (provider) {
            Provider.Codex -> codexKnot(disc, knot)
            Provider.Claude -> claudeSpark(Terracotta)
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
