package com.uulan.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.uulan.app.model.SessionInfo
import top.yukonga.miuix.kmp.basic.Text
import kotlin.math.abs

data class RailButton(
    val icon: ImageVector,
    val label: String,
    val active: Boolean = false,
    val enabled: Boolean = true,
    val tint: Color = Color(0xEBFFFFFF),
    val onClick: () -> Unit,
)

/**
 * The four things done most, always at hand: a see-through strip along the right edge, or along the
 * bottom of a phone held upright ([horizontal]). A swipe along it goes to the host's next display.
 */
@Composable
fun QuickRail(
    horizontal: Boolean,
    buttons: List<RailButton>,
    info: SessionInfo,
    onSwitchDisplay: (Float) -> Unit,
    modifier: Modifier = Modifier,
) {
    val latestSwitch by rememberUpdatedState(onSwitchDisplay)
    val displays = info.displays
    Box(
        modifier.pointerInput(displays.size, horizontal) {
            if (displays.size <= 1) return@pointerInput
            val threshold = 48.dp.toPx()
            awaitEachGesture {
                val down = awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
                var switched = false
                while (true) {
                    val change = awaitPointerEvent(PointerEventPass.Initial).changes
                        .firstOrNull { it.id == down.id && it.pressed } ?: break
                    val moved = change.position - down.position
                    val along = if (horizontal) moved.x else moved.y
                    if (abs(along) > viewConfiguration.touchSlop) change.consume()
                    if (!switched && abs(along) >= threshold) {
                        switched = true
                        latestSwitch(along)
                    }
                }
            }
        },
    ) {
        if (horizontal) {
            Row(Modifier.fillMaxSize()) {
                buttons.forEach { RailButtonView(it, 22, Modifier.weight(1f).fillMaxHeight()) }
            }
        } else {
            Column(Modifier.fillMaxSize()) {
                buttons.forEach { RailButtonView(it, 26, Modifier.weight(1f).fillMaxWidth()) }
            }
        }
        if (displays.size > 1) {
            val dots: @Composable () -> Unit = {
                displays.forEach { d ->
                    val color = if (d.id == info.displayId) Color(0xF2FFFFFF) else Color(0x59FFFFFF)
                    Box(Modifier.size(5.dp).clip(CircleShape).background(color))
                }
            }
            if (horizontal) {
                Row(
                    Modifier.align(Alignment.TopCenter).padding(5.dp),
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                ) { dots() }
            } else {
                Column(
                    Modifier.align(Alignment.CenterStart).padding(5.dp),
                    verticalArrangement = Arrangement.spacedBy(5.dp),
                ) { dots() }
            }
        }
    }
}

@Composable
private fun RailButtonView(button: RailButton, iconDp: Int, modifier: Modifier) {
    val color = when {
        button.active -> PanelStyle.AccentText
        button.enabled -> button.tint
        else -> Color(0x59FFFFFF)
    }
    Column(
        modifier
            .clickable(enabled = button.enabled, role = Role.Button, onClick = button.onClick)
            .semantics { selected = button.active }
            .padding(horizontal = 2.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(6.dp, Alignment.CenterVertically),
    ) {
        SessionIcon(button.icon, color, iconDp.dp)
        Text(
            button.label,
            color = color,
            fontSize = 11.sp,
            lineHeight = 13.sp,
            maxLines = 1,
            softWrap = false,
            overflow = TextOverflow.Visible,
            textAlign = TextAlign.Center,
        )
    }
}

/** The rail put away: a small see-through tab on its edge, easier to hit than it looks. */
@Composable
fun QuickRailHandle(horizontal: Boolean, onExpand: () -> Unit, modifier: Modifier = Modifier) {
    Box(
        modifier
            .clickable(onClickLabel = "展开工具栏", role = Role.Button, onClick = onExpand)
            .padding(top = if (horizontal) 18.dp else 0.dp, start = if (horizontal) 0.dp else 18.dp),
    ) {
        Box(
            Modifier
                .size(if (horizontal) 76.dp else 22.dp, if (horizontal) 22.dp else 76.dp)
                .clip(RoundedCornerShape(10.dp))
                .background(Color(0x99595959)),
            contentAlignment = Alignment.Center,
        ) {
            SessionIcon(
                if (horizontal) SessionIcons.Up else SessionIcons.Back,
                Color(0xE6FFFFFF),
                18.dp,
                label = "展开工具栏",
            )
        }
    }
}
