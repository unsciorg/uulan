package com.uulan.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.uulan.app.model.SecondScreenLabels
import top.yukonga.miuix.kmp.basic.Text
import top.yukonga.miuix.kmp.theme.MiuixTheme

/** Why a computer (DiscoveredHost.secondScreen) can't take a second screen now, or null. */
fun noSecondScreen(state: String): String? = when (state) {
    "old" -> "当副屏要先更新那台电脑上的 uulan"
    "no" -> "当副屏要先在那台电脑的「副屏」页装好驱动"
    else -> null
}

/**
 * What this phone is to be for a computer, asked before connecting. Drawn, not told: the phone is
 * the blue one; worked by hand here, or beside the computer that keeps the keyboard.
 */
@Composable
fun UseChoice(asScreen: Boolean, labels: SecondScreenLabels, unavailable: String?, onChange: (Boolean) -> Unit) {
    val primary = MiuixTheme.colorScheme.primary
    val quiet = MiuixTheme.colorScheme.onSurfaceVariantSummary
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            UseTile(labels.control, !asScreen, true, Modifier.weight(1f), { onChange(false) }) {
                Device(SessionIcons.Touch, primary, 74.dp)
            }
            UseTile(labels.screen, asScreen, unavailable == null, Modifier.weight(1f), { onChange(true) }) {
                Device(SessionIcons.Keyboard, quiet, 54.dp)
                Device(SessionIcons.Pointer, primary, 46.dp)
            }
        }
        if (unavailable != null) Text(unavailable, fontSize = 12.sp, color = quiet, modifier = Modifier.padding(horizontal = 4.dp))
    }
}

@Composable
private fun Device(icon: ImageVector, color: Color, width: Dp) {
    val shape = RoundedCornerShape(6.dp)
    Box(
        Modifier.size(width, 42.dp).clip(shape).background(color.copy(alpha = 0.14f)).border(1.2.dp, color, shape),
        contentAlignment = Alignment.Center,
    ) { SessionIcon(icon, color, 20.dp) }
}

@Composable
private fun UseTile(
    label: String,
    selected: Boolean,
    enabled: Boolean,
    modifier: Modifier,
    onClick: () -> Unit,
    picture: @Composable () -> Unit,
) {
    val shape = RoundedCornerShape(14.dp)
    val primary = MiuixTheme.colorScheme.primary
    Column(
        modifier
            .alpha(if (enabled) 1f else 0.45f)
            .clip(shape)
            .background(if (selected) primary.copy(alpha = 0.10f) else MiuixTheme.colorScheme.secondaryContainer)
            .border(2.dp, if (selected) primary else Color.Transparent, shape)
            .selectable(selected = selected, enabled = enabled, role = Role.RadioButton, onClick = onClick)
            .fillMaxWidth()
            .padding(vertical = 14.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Row(Modifier.height(44.dp), Arrangement.spacedBy(3.dp), Alignment.CenterVertically) { picture() }
        Text(
            label,
            fontSize = 15.sp,
            fontWeight = FontWeight.SemiBold,
            color = if (selected) primary else MiuixTheme.colorScheme.onSurface,
        )
    }
}
