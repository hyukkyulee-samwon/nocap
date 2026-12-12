package com.nocap.mobile.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import com.nocap.mobile.core.Provider

@Immutable
data class InstrumentTokens(
    val background: Color,
    val surface: Color,
    val well: Color,
    val border: Color,
    val ink: Color,
    val mutedInk: Color,
    val signalOrange: Color,
    val dark: Boolean,
)

private val Stone = InstrumentTokens(
    background = Color(0xFFE7E6DF), surface = Color(0xFFF3F2EC),
    well = Color(0xFFDCDAD1), border = Color(0xFFC8C7BE),
    ink = Color(0xFF181816), mutedInk = Color(0xFF55554F),
    signalOrange = Color(0xFFFF4D00), dark = false,
)
private val Gunmetal = InstrumentTokens(
    background = Color(0xFF121211), surface = Color(0xFF1A1A18),
    well = Color(0xFF0E0E0D), border = Color(0xFF2E2E2A),
    ink = Color(0xFFF3F2EC), mutedInk = Color(0xFFA8A79E),
    signalOrange = Color(0xFFFF5500), dark = true,
)

internal fun instrumentTokens(dark: Boolean) = if (dark) Gunmetal else Stone
val LocalInstrumentTokens = staticCompositionLocalOf { Stone }

// Keep system fonts (including Hangul fallback) on titles and prose.
internal fun TextStyle.telemetry() = copy(fontFamily = FontFamily.Monospace, fontFeatureSettings = "tnum")

val NocapTypography = Typography().let { base ->
    base.copy(
        labelSmall = base.labelSmall.telemetry().copy(
            fontSize = 10.5.sp, lineHeight = 14.sp, letterSpacing = 0.06.em, fontWeight = FontWeight.SemiBold,
        ),
        labelMedium = base.labelMedium.telemetry(),
        labelLarge = base.labelLarge.telemetry(),
    )
}

private fun InstrumentTokens.scheme(): ColorScheme {
    val base = if (dark) darkColorScheme() else lightColorScheme()
    return base.copy(
        primary = ink, onPrimary = surface, primaryContainer = well, onPrimaryContainer = ink,
        inversePrimary = surface,
        secondary = mutedInk, onSecondary = surface, secondaryContainer = well, onSecondaryContainer = ink,
        tertiary = ink, onTertiary = surface, tertiaryContainer = well, onTertiaryContainer = ink,
        background = background, onBackground = ink, surface = surface, onSurface = ink,
        surfaceVariant = well, onSurfaceVariant = mutedInk, surfaceTint = ink,
        inverseSurface = ink, inverseOnSurface = surface, outline = mutedInk, outlineVariant = border,
        error = if (dark) Color(0xFFFDA4AF) else Color(0xFFB42340),
        onError = if (dark) Color(0xFF4C0519) else Color.White,
        errorContainer = if (dark) Color(0xFF4C0519) else Color(0xFFFFE4E6),
        onErrorContainer = if (dark) Color(0xFFFECDD3) else Color(0xFF881337),
        scrim = Color.Black, surfaceBright = surface, surfaceDim = background,
        surfaceContainerLowest = well, surfaceContainerLow = surface,
        surfaceContainer = surface, surfaceContainerHigh = well, surfaceContainerHighest = border,
    )
}

private val Night = Gunmetal.scheme()
internal val Day = Stone.scheme()

@Composable
fun NocapTheme(content: @Composable () -> Unit) {
    val tokens = instrumentTokens(isSystemInDarkTheme())
    CompositionLocalProvider(LocalInstrumentTokens provides tokens) {
        MaterialTheme(colorScheme = if (tokens.dark) Night else Day, typography = NocapTypography, content = content)
    }
}

/**
 * The provider's micro-accent, shared with the Mac app: monochrome for Codex,
 * terracotta for Claude, Gemini blue for Antigravity. Use for fills, dots and
 * borders, not for small text.
 */
internal val Provider.brand: Color
    @Composable get() = providerAccent(this, LocalInstrumentTokens.current.dark).accent

/** The micro-accent adjusted to stay readable as text on the current theme. */
@Composable
internal fun Provider.accent(): Color = providerAccent(this, LocalInstrumentTokens.current.dark).accentInk

@Composable
internal fun amber() = StatusColors.ink(AgentInboxStatus.NeedsYou, LocalInstrumentTokens.current.dark)

@Composable
internal fun Pill(text: String, color: Color, dot: Boolean = false, modifier: Modifier = Modifier) {
    Surface(modifier, color = color.copy(alpha = .13f), contentColor = color, shape = CircleShape) {
        Row(Modifier.padding(horizontal = 9.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp)) {
            if (dot) Surface(Modifier.size(6.dp), shape = CircleShape, color = color) {}
            Text(text, style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold, maxLines = 1)
        }
    }
}

@Composable
internal fun BrandDot(provider: Provider, modifier: Modifier = Modifier) {
    Surface(modifier.size(8.dp), shape = CircleShape, color = provider.brand) {}
}
