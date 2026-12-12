package com.nocap.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import java.util.Locale

private val moduleShape = RoundedCornerShape(10.dp)
private val wellShape = RoundedCornerShape(7.dp)

@Composable
internal fun InstrumentModule(
    modifier: Modifier = Modifier,
    active: Boolean = false,
    accent: Color? = null,
    onClick: (() -> Unit)? = null,
    padding: PaddingValues = PaddingValues(14.dp),
    spacing: Dp = 10.dp,
    content: @Composable ColumnScope.() -> Unit,
) {
    val tokens = LocalInstrumentTokens.current
    val rail = accent ?: tokens.signalOrange.takeIf { active }
    Surface(
        modifier.fillMaxWidth(),
        shape = moduleShape,
        color = tokens.surface,
        contentColor = tokens.ink,
        border = if (active) BorderStroke(2.dp, tokens.signalOrange) else BorderStroke(1.dp, tokens.border),
        shadowElevation = if (active) 3.dp else 0.dp,
    ) {
        Box {
            val click = if (onClick == null) Modifier else Modifier.clickable(role = Role.Button, onClick = onClick)
            Column(
                Modifier.fillMaxWidth().then(click).padding(start = if (rail == null) 0.dp else 5.dp).padding(padding),
                verticalArrangement = Arrangement.spacedBy(spacing),
                content = content,
            )
            // The bar follows the measured content, even when an accordion is animating.
            if (rail != null) {
                Box(Modifier.matchParentSize().padding(start = 3.dp, top = 9.dp, bottom = 9.dp)) {
                    Spacer(
                        Modifier.fillMaxHeight().width(if (active) 4.dp else 2.dp)
                            .shadow(if (active) 2.dp else 0.dp, CircleShape)
                            .background(rail, CircleShape),
                    )
                }
            }
        }
    }
}

@Composable
internal fun InstrumentWell(
    modifier: Modifier = Modifier,
    padding: PaddingValues = PaddingValues(10.dp),
    spacing: Dp = 6.dp,
    content: @Composable ColumnScope.() -> Unit,
) {
    val tokens = LocalInstrumentTokens.current
    Surface(
        modifier.fillMaxWidth(), shape = wellShape, color = tokens.well,
        contentColor = tokens.ink, border = BorderStroke(1.dp, tokens.border),
    ) {
        Column(Modifier.fillMaxWidth().padding(padding), verticalArrangement = Arrangement.spacedBy(spacing), content = content)
    }
}

@Composable
internal fun InstrumentKey(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    selected: Boolean? = null,
    primary: Boolean = false,
    contentPadding: PaddingValues = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
    content: @Composable RowScope.() -> Unit,
) {
    val tokens = LocalInstrumentTokens.current
    val engaged = selected == true
    val background = when {
        !enabled -> tokens.well
        primary -> tokens.signalOrange
        engaged -> tokens.ink
        else -> tokens.surface
    }
    val foreground = when {
        !enabled -> tokens.mutedInk
        primary -> instrumentTokens(false).ink
        engaged -> tokens.surface
        else -> tokens.ink
    }
    val state = if (selected == null) Modifier else Modifier.semantics { this.selected = selected }
    Surface(
        onClick = onClick, enabled = enabled, modifier = modifier.then(state), shape = wellShape,
        color = background, contentColor = foreground, shadowElevation = if (enabled && !engaged) 1.dp else 0.dp,
        border = BorderStroke(1.dp, if (enabled && (primary || engaged)) background else tokens.border),
    ) {
        ProvideTextStyle(MaterialTheme.typography.labelMedium) {
            Row(
                Modifier.heightIn(min = 40.dp).padding(contentPadding),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.Center,
                content = content,
            )
        }
    }
}

@Composable
internal fun InstrumentLabel(
    text: String,
    modifier: Modifier = Modifier,
    color: Color = LocalContentColor.current,
) {
    Text(
        text.uppercase(Locale.ROOT), modifier, color = color, style = NocapTypography.labelSmall,
        maxLines = 1, overflow = TextOverflow.Ellipsis,
    )
}

@Composable
internal fun HardwareLed(
    color: Color,
    modifier: Modifier = Modifier,
    lit: Boolean = true,
    size: Dp = 8.dp,
) {
    val tokens = LocalInstrumentTokens.current
    Surface(
        modifier.size(size), shape = CircleShape, color = if (lit) color else tokens.well,
        border = BorderStroke(1.dp, if (lit) tokens.ink.copy(alpha = .24f) else tokens.mutedInk),
    ) {}
}
