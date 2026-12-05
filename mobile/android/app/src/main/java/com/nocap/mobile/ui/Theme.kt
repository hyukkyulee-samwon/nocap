package com.nocap.mobile.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.Provider

// Tailwind zinc, the same ramp the Mac app uses.
private val Zinc50 = Color(0xFFFAFAFA)
private val Zinc100 = Color(0xFFF4F4F5)
private val Zinc200 = Color(0xFFE4E4E7)
private val Zinc300 = Color(0xFFD4D4D8)
private val Zinc400 = Color(0xFFA1A1AA)
private val Zinc500 = Color(0xFF71717A)
private val Zinc600 = Color(0xFF52525B)
private val Zinc700 = Color(0xFF3F3F46)
private val Zinc800 = Color(0xFF27272A)
private val Zinc900 = Color(0xFF18181B)
private val Zinc925 = Color(0xFF111113)
private val Zinc950 = Color(0xFF09090B)

// Every role is set explicitly. Any role left to the Material baseline shows
// up as lavender in drawers, sheets, dialogs and selected rows.
private val Night = darkColorScheme(
    primary = Zinc100, onPrimary = Zinc900,
    primaryContainer = Zinc700, onPrimaryContainer = Zinc50,
    inversePrimary = Zinc900,
    secondary = Zinc400, onSecondary = Zinc900,
    secondaryContainer = Zinc800, onSecondaryContainer = Zinc100,
    tertiary = Zinc300, onTertiary = Zinc900,
    tertiaryContainer = Zinc800, onTertiaryContainer = Zinc100,
    background = Zinc950, onBackground = Zinc100,
    surface = Zinc900, onSurface = Zinc100,
    surfaceVariant = Zinc800, onSurfaceVariant = Zinc400,
    surfaceTint = Zinc100,
    inverseSurface = Zinc100, inverseOnSurface = Zinc900,
    error = Color(0xFFFDA4AF), onError = Color(0xFF4C0519),
    errorContainer = Color(0xFF4C0519), onErrorContainer = Color(0xFFFECDD3),
    outline = Zinc500, outlineVariant = Zinc700,
    scrim = Color.Black,
    surfaceBright = Zinc800, surfaceDim = Zinc950,
    surfaceContainerLowest = Zinc950, surfaceContainerLow = Zinc925,
    surfaceContainer = Zinc900, surfaceContainerHigh = Zinc800,
    surfaceContainerHighest = Zinc700,
)

private val Day = lightColorScheme(
    primary = Zinc900, onPrimary = Color.White,
    primaryContainer = Zinc200, onPrimaryContainer = Zinc900,
    inversePrimary = Zinc100,
    secondary = Zinc600, onSecondary = Color.White,
    secondaryContainer = Zinc200, onSecondaryContainer = Zinc900,
    tertiary = Zinc700, onTertiary = Color.White,
    tertiaryContainer = Zinc100, onTertiaryContainer = Zinc800,
    background = Zinc50, onBackground = Zinc900,
    surface = Color.White, onSurface = Zinc900,
    surfaceVariant = Zinc200, onSurfaceVariant = Zinc600,
    surfaceTint = Zinc900,
    inverseSurface = Zinc900, inverseOnSurface = Zinc100,
    error = Color(0xFFB42340), onError = Color.White,
    errorContainer = Color(0xFFFFE4E6), onErrorContainer = Color(0xFF881337),
    outline = Zinc500, outlineVariant = Zinc300,
    scrim = Color.Black,
    surfaceBright = Color.White, surfaceDim = Zinc200,
    surfaceContainerLowest = Color.White, surfaceContainerLow = Zinc100,
    surfaceContainer = Zinc100, surfaceContainerHigh = Zinc200,
    surfaceContainerHighest = Zinc300,
)

@Composable
fun NocapTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = if (isSystemInDarkTheme()) Night else Day, content = content)
}

/** The brand colour shared with the Mac app. Use for fills, dots and borders, not for small text. */
internal val Provider.brand: Color
    get() = when (this) {
        Provider.Codex -> Color(0xFF10B981)
        Provider.Claude -> Color(0xFFC77750)
        Provider.Antigravity -> Color(0xFF6366F1)
    }

/** The brand colour adjusted to stay readable as text on the current theme. */
@Composable
internal fun Provider.accent(): Color = when (this) {
    Provider.Codex -> if (isSystemInDarkTheme()) Color(0xFF34D399) else Color(0xFF047857)
    Provider.Claude -> if (isSystemInDarkTheme()) Color(0xFFEBB899) else Color(0xFF915030)
    Provider.Antigravity -> if (isSystemInDarkTheme()) Color(0xFFA5B4FC) else Color(0xFF4338CA)
}

/** Accent of the provider whose transcript is on screen; drives link colour in Markdown. */
internal val LocalAccent = compositionLocalOf { Color.Unspecified }

@Composable
internal fun amber() = if (isSystemInDarkTheme()) Color(0xFFFBBF24) else Color(0xFF92400E)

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
