package com.uulan.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import top.yukonga.miuix.kmp.basic.Slider
import top.yukonga.miuix.kmp.basic.Switch
import top.yukonga.miuix.kmp.basic.Text
import kotlin.math.roundToInt

/** The look of everything over the picture: dark and see-through whatever the app's own theme. */
object PanelStyle {
    val Accent = Color(0xFF3373FF)

    /** Blue on a dark, see-through ground: lighter, to be read. */
    val AccentText = Color(0xFF6BA6FF)
    val Danger = Color(0xFFFF6B66)
    val Good = Color(0xFF34C759)
    val Warning = Color(0xFFFF9F0A)
    val Secondary = Color(0x94FFFFFF)

    /** No blur behind: it would be drawn again for every frame of the stream. */
    val Ground = Color(0xE612141A)
    val Card = Color(0x1CFFFFFF)
    val Rail = Color(0x8C000000)
    val RowHeight = 46.dp
}

private const val DISABLED = 0.45f

/** A page's title, with the way back to the page before (null: there is none). */
@Composable
fun PanelHeader(title: String, onBack: (() -> Unit)?) {
    Box(Modifier.fillMaxWidth().height(48.dp), contentAlignment = Alignment.Center) {
        Text(
            title,
            color = Color.White,
            fontSize = 16.sp,
            fontWeight = FontWeight.SemiBold,
            modifier = Modifier.semantics { heading() },
        )
        if (onBack != null) {
            Box(
                Modifier.align(Alignment.CenterStart).size(48.dp)
                    .clickable(onClickLabel = "返回", role = Role.Button, onClick = onBack),
                contentAlignment = Alignment.Center,
            ) {
                SessionIcon(SessionIcons.Back, Color.White, 22.dp, label = "返回")
            }
        }
    }
}

@Composable
fun PanelCard(content: @Composable ColumnScope.() -> Unit) {
    Column(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(14.dp)).background(PanelStyle.Card),
        content = content,
    )
}

@Composable
fun PanelHeading(text: String) {
    Text(
        text = text,
        color = PanelStyle.Secondary,
        fontSize = 13.sp,
        fontWeight = FontWeight.Medium,
        modifier = Modifier.padding(start = 4.dp, top = 2.dp).semantics { heading() },
    )
}

@Composable
fun PanelNote(text: String, modifier: Modifier = Modifier) {
    Text(text = text, color = PanelStyle.Secondary, fontSize = 11.5.sp, lineHeight = 15.sp, modifier = modifier)
}

@Composable
fun PanelToggle(title: String, isOn: Boolean, note: String? = null, enabled: Boolean = true, onChange: () -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .toggleable(value = isOn, enabled = enabled, role = Role.Switch) { onChange() }
            .alpha(if (enabled) 1f else DISABLED)
            .heightIn(min = PanelStyle.RowHeight)
            .padding(horizontal = 14.dp, vertical = 7.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(title, color = Color.White, fontSize = 14.sp)
            if (note != null) PanelNote(note)
        }
        // (The row takes the touches.)
        Switch(checked = isOn, onCheckedChange = null, enabled = enabled)
    }
}

/** Goes on to a page (›) or, without [goesOn], just does something. */
@Composable
fun PanelRow(
    title: String,
    value: String? = null,
    goesOn: Boolean = true,
    enabled: Boolean = true,
    tint: Color = Color.White,
    onClick: () -> Unit,
) {
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
            .alpha(if (enabled) 1f else DISABLED)
            .heightIn(min = PanelStyle.RowHeight)
            .padding(horizontal = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text(title, color = tint, fontSize = 14.sp, modifier = Modifier.weight(1f))
        if (value != null) {
            Text(value, color = PanelStyle.Secondary, fontSize = 13.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        if (goesOn) SessionIcon(SessionIcons.Next, Color(0x66FFFFFF), 16.dp)
    }
}

/** One of several, the chosen one with a filled mark. */
@Composable
fun PanelChoice(title: String, chosen: Boolean, detail: String? = null, enabled: Boolean = true, onClick: () -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .selectable(selected = chosen, enabled = enabled, role = Role.RadioButton, onClick = onClick)
            .alpha(if (enabled) 1f else DISABLED)
            .heightIn(min = PanelStyle.RowHeight)
            .padding(horizontal = 14.dp, vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Box(
            Modifier
                .size(18.dp)
                .border(1.6.dp, if (chosen) PanelStyle.AccentText else Color(0x73FFFFFF), CircleShape),
            contentAlignment = Alignment.Center,
        ) {
            if (chosen) Box(Modifier.size(9.dp).clip(CircleShape).background(PanelStyle.AccentText))
        }
        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(title, color = Color.White, fontSize = 14.sp)
            if (detail != null) Text(detail, color = PanelStyle.Secondary, fontSize = 11.5.sp)
        }
    }
}

data class Segment<T>(val value: T, val title: String, val detail: String? = null)

/** A row of choices with the chosen one in blue. */
@Composable
fun <T> PanelSegments(options: List<Segment<T>>, selection: T, enabled: Boolean = true, onSelect: (T) -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .alpha(if (enabled) 1f else DISABLED)
            .clip(RoundedCornerShape(12.dp))
            .background(Color(0x47000000))
            .padding(3.dp),
        horizontalArrangement = Arrangement.spacedBy(3.dp),
    ) {
        options.forEach { o ->
            val on = o.value == selection
            Column(
                Modifier
                    .weight(1f)
                    .height(if (o.detail == null) 34.dp else 42.dp)
                    .clip(RoundedCornerShape(9.dp))
                    .background(if (on) PanelStyle.Accent else Color.Transparent)
                    .selectable(selected = on, enabled = enabled, role = Role.RadioButton) { if (!on) onSelect(o.value) },
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.Center,
            ) {
                Text(
                    o.title,
                    color = if (on) Color.White else Color(0xBFFFFFFF),
                    fontSize = 13.sp,
                    lineHeight = 16.sp,
                    fontWeight = if (on) FontWeight.SemiBold else FontWeight.Normal,
                    maxLines = 1,
                    softWrap = false,
                )
                if (o.detail != null) {
                    Text(
                        o.detail,
                        color = if (on) Color(0xCCFFFFFF) else Color(0x99FFFFFF),
                        fontSize = 10.sp,
                        lineHeight = 12.sp,
                        maxLines = 1,
                    )
                }
            }
        }
    }
}

/** A slider that says its value; [onEnd] when the finger has left it. */
@Composable
fun PanelSlider(
    title: String,
    value: Float,
    range: ClosedFloatingPointRange<Float>,
    step: Float,
    label: (Float) -> String,
    enabled: Boolean = true,
    onEnd: (Float) -> Unit,
) {
    var live by remember { mutableStateOf<Float?>(null) }
    val now = live ?: value
    val span = range.endInclusive - range.start
    Column(
        Modifier.fillMaxWidth().alpha(if (enabled) 1f else DISABLED).padding(horizontal = 14.dp, vertical = 9.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            Text(title, color = Color.White, fontSize = 14.sp)
            Text(label(now), color = PanelStyle.AccentText, fontSize = 13.sp)
        }
        Slider(
            value = ((now - range.start) / span).coerceIn(0f, 1f),
            onValueChange = { live = range.start + (it * span / step).roundToInt() * step },
            onValueChangeFinished = {
                live?.let { if (it != value) onEnd(it) }
                live = null
            },
            enabled = enabled,
        )
    }
}

/** A square at the top of the panel: one tap, done. */
@Composable
fun PanelTile(
    icon: ImageVector,
    title: String,
    active: Boolean = false,
    tint: Color = Color.White,
    enabled: Boolean = true,
    onClick: () -> Unit,
) {
    Column(
        Modifier
            .size(66.dp, 64.dp)
            .alpha(if (enabled) 1f else DISABLED)
            .clip(RoundedCornerShape(14.dp))
            .background(if (active) PanelStyle.Accent else PanelStyle.Card)
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
            .semantics { selected = active },
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(6.dp, Alignment.CenterVertically),
    ) {
        val color = if (active) Color.White else tint
        SessionIcon(icon, color, 23.dp)
        Text(title, color = color, fontSize = 11.sp, lineHeight = 13.sp, maxLines = 1, textAlign = TextAlign.Center)
    }
}
