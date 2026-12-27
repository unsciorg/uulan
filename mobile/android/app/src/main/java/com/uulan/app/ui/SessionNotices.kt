package com.uulan.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.uulan.app.core.ActiveSessionState
import com.uulan.app.input.DisplaySwitcher
import com.uulan.app.model.TransferItem
import top.yukonga.miuix.kmp.basic.Text

/*
 * What only informs over the picture: stats, notices, transfers.
 */

private val HudGround = Color(0x9E000000)
private val HudBorder = Color(0x4DFFFFFF)

/** Stats in the black beside the picture, in the corner clear of the screen's rounding. */
@Composable
fun BoxScope.StatsColumn(session: ActiveSessionState, elapsedSeconds: Long, width: Dp) {
    val stats = session.stats
    val lines = buildList {
        add(DisplaySwitcher.formatDuration(elapsedSeconds))
        add("${stats.fps} fps")
        add("${String.format("%.1f", stats.mbps)} Mbps")
        add("RTT ${stats.rttMs}ms")
        if (stats.decodeMs > 0.0) add("dec ${String.format("%.1f", stats.decodeMs)}ms")
        if (stats.height > 0) add("${stats.width}×${stats.height}")
        if (stats.codecLabel.isNotEmpty()) add(stats.codecLabel)
    }
    Column(
        Modifier.align(Alignment.TopStart).width(width).padding(start = 14.dp, top = 20.dp),
        verticalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        lines.forEach { line ->
            Text(
                text = line,
                color = Color(0xD9FFFFFF),
                fontSize = 10.sp,
                lineHeight = 14.sp,
                fontFamily = FontFamily.Monospace,
                softWrap = false,
                maxLines = 1,
                overflow = TextOverflow.Visible,
            )
        }
    }
}

/** Along the top: the stats where there is no black for them, and the way out of a zoom. */
@Composable
fun BoxScope.TopLine(stats: String?, zoom: Float?, start: Dp, end: Dp, top: Dp, onShowWhole: () -> Unit) {
    Row(
        Modifier.align(Alignment.TopStart).fillMaxWidth().padding(start = start, end = end, top = top),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Box(Modifier.weight(1f)) {
            if (!stats.isNullOrEmpty()) {
                Text(
                    text = stats,
                    color = Color.White,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier
                        .clip(CircleShape)
                        .background(HudGround)
                        .padding(horizontal = 10.dp, vertical = 5.dp),
                )
            }
        }
        if (zoom != null) {
            Row(
                Modifier
                    .clip(CircleShape)
                    .clickable(onClickLabel = "完整显示", role = Role.Button, onClick = onShowWhole)
                    .padding(5.dp)
                    .clip(CircleShape)
                    .background(HudGround)
                    .height(30.dp)
                    .padding(horizontal = 11.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                SessionIcon(SessionIcons.Shrink, Color.White, 15.dp, label = "完整显示")
                Text("${String.format("%.1f", zoom)}×", color = Color.White, fontSize = 12.sp, fontWeight = FontWeight.Medium)
            }
        }
    }
}

@Composable
fun BoxScope.Notice(text: String, top: Dp, coveredRight: Dp) {
    Box(
        Modifier.align(Alignment.TopStart).fillMaxWidth().padding(end = coveredRight).padding(horizontal = 24.dp),
        contentAlignment = Alignment.TopCenter,
    ) {
        Text(
            text = text,
            color = Color.White,
            fontSize = 13.sp,
            fontWeight = FontWeight.Medium,
            textAlign = TextAlign.Center,
            modifier = Modifier
                .padding(top = top)
                .clip(RoundedCornerShape(10.dp))
                .background(Color(0xD6000000))
                .padding(horizontal = 14.dp, vertical = 8.dp),
        )
    }
}

@Composable
fun BoxScope.TransferBarOverlay(
    transfers: List<TransferItem>,
    coveredRight: Dp,
    coveredBottom: Dp,
    onCancel: (dir: String) -> Unit,
) {
    if (transfers.isEmpty()) return
    Column(
        modifier = Modifier
            .align(Alignment.BottomCenter)
            .windowInsetsPadding(WindowInsets.displayCutout.only(WindowInsetsSides.Left))
            .padding(start = 16.dp, end = 16.dp + coveredRight, top = 8.dp, bottom = coveredBottom + 10.dp)
            .widthIn(max = 460.dp)
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(Color(0xE6141822))
            .border(1.dp, HudBorder, RoundedCornerShape(14.dp))
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        transfers.forEach { item ->
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    val prefix = if (item.dir == "send") "↑" else "↓"
                    Text(
                        text = "$prefix ${item.title}",
                        color = Color.White,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    Spacer(Modifier.size(8.dp))
                    Text(
                        text = if (item.cancelling) "正在取消…" else "取消",
                        color = if (item.cancelling) Color.White.copy(alpha = 0.45f) else Color(0xFF79A8FF),
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        modifier = Modifier
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(enabled = !item.cancelling) { onCancel(item.dir) }
                            .padding(horizontal = 6.dp, vertical = 2.dp),
                    )
                }
                val fraction = (item.fraction ?: 0f).coerceIn(0f, 1f)
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(4.dp)
                        .clip(RoundedCornerShape(2.dp))
                        .background(Color.White.copy(alpha = 0.18f)),
                ) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth(fraction)
                            .height(4.dp)
                            .background(Color(0xFF4C8DFF)),
                    )
                }
                Text(
                    text = item.detail,
                    color = Color.White.copy(alpha = 0.72f),
                    fontSize = 11.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}
