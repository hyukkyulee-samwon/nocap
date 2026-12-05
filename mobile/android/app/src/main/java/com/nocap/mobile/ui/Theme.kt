package com.nocap.mobile.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.Provider

// The unified workspace palette, shared with the Mac app and with every chat skin.
private val Ink = Color(0xFF111318)
private val Paper = Color(0xFFF4F5F7)

// Every role is set explicitly. Any role left to the Material baseline shows
// up as lavender in drawers, sheets, dialogs and selected rows.
// OLED Pro.
private val Night = darkColorScheme(
    primary = Paper, onPrimary = Ink,
    primaryContainer = Color(0xFF2A2F3D), onPrimaryContainer = Color(0xFFF2F4F8),
    inversePrimary = Ink,
    secondary = Color(0xFF939AA8), onSecondary = Ink,
    secondaryContainer = Color(0xFF1C202B), onSecondaryContainer = Color(0xFFF2F4F8),
    tertiary = Color(0xFFC5CAD3), onTertiary = Ink,
    tertiaryContainer = Color(0xFF1C202B), onTertiaryContainer = Color(0xFFF2F4F8),
    background = Color(0xFF0C0D10), onBackground = Color(0xFFF2F4F8),
    surface = Color(0xFF14171F), onSurface = Color(0xFFF2F4F8),
    surfaceVariant = Color(0xFF1C202B), onSurfaceVariant = Color(0xFF939AA8),
    surfaceTint = Paper,
    inverseSurface = Paper, inverseOnSurface = Ink,
    error = Color(0xFFFDA4AF), onError = Color(0xFF4C0519),
    errorContainer = Color(0xFF4C0519), onErrorContainer = Color(0xFFFECDD3),
    outline = Color(0xFF646B7A), outlineVariant = Color(0xFF232734),
    scrim = Color.Black,
    surfaceBright = Color(0xFF1C202B), surfaceDim = Color(0xFF0C0D10),
    surfaceContainerLowest = Color(0xFF0C0D10), surfaceContainerLow = Color(0xFF111318),
    surfaceContainer = Color(0xFF14171F), surfaceContainerHigh = Color(0xFF1C202B),
    surfaceContainerHighest = Color(0xFF232734),
)

// Clean Pro.
internal val Day = lightColorScheme(
    primary = Ink, onPrimary = Color.White,
    primaryContainer = Color(0xFFE5E7EB), onPrimaryContainer = Ink,
    inversePrimary = Paper,
    secondary = Color(0xFF646B7A), onSecondary = Color.White,
    secondaryContainer = Color(0xFFF1F3F7), onSecondaryContainer = Ink,
    tertiary = Color(0xFF3A4052), onTertiary = Color.White,
    tertiaryContainer = Color(0xFFF1F3F7), onTertiaryContainer = Ink,
    background = Color.White, onBackground = Ink,
    surface = Color.White, onSurface = Ink,
    surfaceVariant = Color(0xFFF1F3F7), onSurfaceVariant = Color(0xFF646B7A),
    surfaceTint = Ink,
    inverseSurface = Ink, inverseOnSurface = Paper,
    error = Color(0xFFB42340), onError = Color.White,
    errorContainer = Color(0xFFFFE4E6), onErrorContainer = Color(0xFF881337),
    outline = Color(0xFF8A919E), outlineVariant = Color(0xFFE5E7EB),
    scrim = Color.Black,
    surfaceBright = Color.White, surfaceDim = Color(0xFFE5E7EB),
    surfaceContainerLowest = Color.White, surfaceContainerLow = Color(0xFFF7F8FA),
    surfaceContainer = Color(0xFFF7F8FA), surfaceContainerHigh = Color(0xFFF1F3F7),
    surfaceContainerHighest = Color(0xFFE5E7EB),
)

@Composable
fun NocapTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = if (isSystemInDarkTheme()) Night else Day, content = content)
}

/**
 * The provider's micro-accent, shared with the Mac app: monochrome for Codex,
 * terracotta for Claude, Gemini blue for Antigravity. Use for fills, dots and
 * borders, not for small text.
 */
internal val Provider.brand: Color
    @Composable get() = providerChatSkin(this, isSystemInDarkTheme()).accent

/** The micro-accent adjusted to stay readable as text on the current theme. */
@Composable
internal fun Provider.accent(): Color = providerChatSkin(this, isSystemInDarkTheme()).accentInk

@Composable
internal fun amber() = StatusColors.ink(AgentInboxStatus.NeedsYou, isSystemInDarkTheme())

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
