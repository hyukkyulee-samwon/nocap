@file:OptIn(androidx.compose.foundation.layout.ExperimentalLayoutApi::class)

package com.nocap.mobile.ui.quotas

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.*
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import java.time.Duration
import java.time.Instant

internal fun RemoteQuotaWindow.remaining() =
    (remainingPercent ?: usedPercent?.let { 100 - it })?.takeIf { it.isFinite() }?.coerceIn(0.0, 100.0)

internal fun RemoteQuotaWindow.pin(now: Instant): Int? {
    val end = QuotasFormatting.instant(resetsAt) ?: return null
    val seconds = windowSeconds?.toDouble() ?: when {
        isAggregateWeeklyWindow(this) -> 604800.0
        isPrimary5hWindow(this) -> 18000.0
        else -> return null
    }
    return QuotasFormatting.pacePin(Duration.between(now, end).seconds.toDouble(), seconds)
}

internal fun RemoteQuotas?.reserveFor(provider: Provider): RemoteProtectedCapacity? =
    this?.protectedCapacity?.firstOrNull { it.provider.equals(provider.name, ignoreCase = true) }

internal fun protectedPercent(reserve: RemoteProtectedCapacity?, recommendation: RemoteBurnRecommendation?): Double =
    (reserve?.protectedPct ?: recommendation?.protectedPct ?: 0.0).takeIf { it.isFinite() }?.coerceIn(0.0, 100.0) ?: 0.0

private fun Double?.fraction(): Float =
    this?.takeIf { it.isFinite() }?.coerceIn(0.0, 100.0)?.div(100)?.toFloat() ?: 0f

private fun DrawScope.hatch(left: Float, right: Float, height: Float, color: Color, reverse: Boolean) {
    if (right <= left) return
    clipRect(left, 0f, right, height) {
        var x = left - height
        while (x < right) {
            drawLine(
                color, Offset(x, if (reverse) 0f else height), Offset(x + height, if (reverse) height else 0f),
                strokeWidth = 1.4.dp.toPx(),
            )
            x += 5.dp.toPx()
        }
    }
}

/** The first protectedPct points are the floor. Keep both the amount left and the floor visible. */
@Composable
internal fun LedMeter(
    remaining: Double?,
    color: Color,
    modifier: Modifier = Modifier,
    pin: Int? = null,
    protectedPct: Double = 0.0,
    compact: Boolean = false,
) {
    val tokens = LocalInstrumentTokens.current
    val fill = remaining.fraction()
    val reserve = protectedPct.fraction()
    val target = pin?.coerceIn(0, 100)?.div(100f)
    val description = listOfNotNull(
        pct(remaining),
        pin?.let { tr("남은 시간 $it%", "Time left $it%") },
        if (reserve > 0) tr("보호 ${pct(protectedPct)}", "Protected ${pct(protectedPct)}") else null,
    ).joinToString(", ")
    val barHeight = if (compact) 9.dp else 11.dp
    val foot = if (target != null || reserve > 0f) 7.dp else 0.dp
    Canvas(modifier.fillMaxWidth().height(barHeight + foot).semantics { contentDescription = description }) {
        if (size.width <= 0f) return@Canvas
        val count = if (compact || size.width < 200.dp.toPx()) 12 else 20
        val gap = minOf(2.dp.toPx(), size.width / count / 4)
        val segment = (size.width - (count - 1) * gap) / count
        val stroke = minOf(1.dp.toPx(), segment / 3)
        val h = barHeight.toPx()
        val end = fill * size.width
        val floor = reserve * size.width
        val pinX = target?.times(size.width)

        repeat(count) { i ->
            val left = (segment + gap) * i
            val right = left + segment
            drawRect(tokens.well, Offset(left, 0f), Size(segment, h))
            if (end > left) drawRect(color, Offset(left, 0f), Size(minOf(end, right) - left, h))
            if (pinX != null && remaining != null && end < pinX) {
                hatch(maxOf(left, end), minOf(right, pinX), h, StatusColors.NeedsYou, reverse = false)
            }
            // Opposite diagonals distinguish a reserve from a pace deficit, even in monochrome.
            hatch(left, minOf(right, floor, end), h, tokens.surface.copy(alpha = .86f), reverse = true)
            hatch(maxOf(left, end), minOf(right, floor), h, tokens.mutedInk, reverse = true)
            drawRect(
                if (left < end) color else tokens.border,
                Offset(left + stroke / 2, stroke / 2), Size(segment - stroke, h - stroke), style = Stroke(stroke),
            )
        }
        if (floor > 0f) {
            val y = h + 5.dp.toPx()
            val edge = minOf(floor / 2, 1.dp.toPx())
            val bracket = Path().apply {
                moveTo(edge, h + edge)
                lineTo(edge, y)
                lineTo(floor - edge, y)
                lineTo(floor - edge, h + edge)
            }
            drawPath(bracket, tokens.mutedInk, style = Stroke(1.3.dp.toPx()))
        }
        if (pinX != null) {
            val r = minOf(4.dp.toPx(), size.width / 2)
            val x = pinX.coerceIn(r, size.width - r)
            val triangle = Path().apply {
                moveTo(x, h)
                lineTo(x - r, size.height)
                lineTo(x + r, size.height)
                close()
            }
            drawPath(triangle, tokens.ink)
        }
    }
}

@Composable
internal fun HorizontalVuBar(remaining: Double?, color: Color, modifier: Modifier = Modifier) {
    val tokens = LocalInstrumentTokens.current
    Canvas(modifier.fillMaxWidth().height(7.dp).semantics { contentDescription = pct(remaining) }) {
        val end = size.width * remaining.fraction()
        drawRect(tokens.well)
        drawRect(color, size = Size(end, size.height))
        // Draw over the signal so ticks remain visible at 100% as well as on an empty track.
        for (quarter in 1..3) {
            val x = size.width * quarter / 4f
            drawLine(if (x <= end) tokens.surface else tokens.mutedInk, Offset(x, 0f), Offset(x, size.height), 1.5.dp.toPx())
        }
    }
}

@Composable
internal fun AccountActions(
    account: RemoteAccountCard,
    ui: QuotasUiState,
    write: Boolean,
    onActivate: (Provider, String) -> Unit,
    onStart5h: (String, String) -> Unit,
    onRefresh: ((String) -> Unit)? = null,
) {
    val canSwitch = !account.isActiveLocal && account.hasCredentials
    val windowId = account.startableWindowIds.firstOrNull()?.takeUnless { account.isWeeklyOnly() }
    if (!canSwitch && windowId == null && onRefresh == null) return
    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        if (canSwitch) {
            ActionKey(tr("Mac 전환", "Switch on Mac"), write && ui.activatingAccountId == null,
                ui.activatingAccountId == account.id) { onActivate(account.provider, account.id) }
        }
        if (windowId != null) {
            ActionKey(tr("5h 시작", "Start 5h"), write && ui.starting5hKey == null,
                ui.starting5hKey == "${account.id}:$windowId") { onStart5h(account.id, windowId) }
        }
        if (onRefresh != null) {
            ActionKey(tr("새로고침", "Refresh"), write && !ui.refreshingAll,
                account.id in ui.refreshingAccountIds) { onRefresh(account.id) }
        }
    }
}

@Composable
private fun ActionKey(label: String, enabled: Boolean, busy: Boolean, onClick: () -> Unit) {
    InstrumentKey(onClick, enabled = enabled && !busy) {
        if (busy) {
            CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp, color = LocalContentColor.current)
            Spacer(Modifier.width(5.dp))
        }
        Text(label)
    }
}
