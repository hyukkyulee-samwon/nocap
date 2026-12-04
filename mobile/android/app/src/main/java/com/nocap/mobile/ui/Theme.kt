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

private val Night = darkColorScheme(
    primary = Color(0xFFF4F4F5), onPrimary = Color(0xFF18181B),
    secondary = Color(0xFFA1A1AA), background = Color(0xFF09090B),
    surface = Color(0xFF18181B), surfaceContainer = Color(0xFF18181B),
    surfaceVariant = Color(0xFF27272A), onSurface = Color(0xFFF4F4F5),
    onSurfaceVariant = Color(0xFFA1A1AA), outline = Color(0xFF71717A),
    outlineVariant = Color(0xFF3F3F46), error = Color(0xFFFDA4AF),
)

private val Day = lightColorScheme(
    primary = Color(0xFF18181B), onPrimary = Color.White,
    secondary = Color(0xFF52525B), background = Color(0xFFFAFAFA),
    surface = Color.White, surfaceContainer = Color.White,
    surfaceVariant = Color(0xFFE4E4E7), onSurface = Color(0xFF18181B),
    onSurfaceVariant = Color(0xFF52525B), outline = Color(0xFF71717A),
    outlineVariant = Color(0xFFD4D4D8), error = Color(0xFFB42340),
)

@Composable
fun NocapTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = if (isSystemInDarkTheme()) Night else Day, content = content)
}

@Composable
internal fun Provider.accent(): Color = when (this) {
    Provider.Codex -> if (isSystemInDarkTheme()) Color(0xFF34D399) else Color(0xFF047857)
    Provider.Claude -> if (isSystemInDarkTheme()) Color(0xFFFBAD80) else Color(0xFF9A461D)
    Provider.Antigravity -> if (isSystemInDarkTheme()) Color(0xFFA5B4FC) else Color(0xFF4338CA)
}

@Composable
internal fun amber() = if (isSystemInDarkTheme()) Color(0xFFFBBF24) else Color(0xFF92400E)

@Composable
internal fun Pill(text: String, color: Color, dot: Boolean = false) {
    Surface(color = color.copy(alpha = .13f), contentColor = color, shape = CircleShape) {
        Row(Modifier.padding(horizontal = 9.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp)) {
            if (dot) Surface(Modifier.size(6.dp), shape = CircleShape, color = color) {}
            Text(text, style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold)
        }
    }
}
