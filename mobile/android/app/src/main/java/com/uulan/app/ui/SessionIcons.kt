package com.uulan.app.ui

import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ColorFilter
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.addPathNodes
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

/** Line icons of the session's controls on a 24 grid (the icon set has none for most of these). */
object SessionIcons {
    private fun lines(name: String, vararg paths: String, filled: String? = null): ImageVector =
        ImageVector.Builder(name, 24.dp, 24.dp, 24f, 24f).apply {
            for (p in paths) {
                addPath(
                    pathData = addPathNodes(p),
                    stroke = SolidColor(Color.White),
                    strokeLineWidth = 1.6f,
                    strokeLineCap = StrokeCap.Round,
                    strokeLineJoin = StrokeJoin.Round,
                )
            }
            if (filled != null) addPath(pathData = addPathNodes(filled), fill = SolidColor(Color.White))
        }.build()

    private fun circle(cx: Float, cy: Float, r: Float) =
        "M${cx - r} ${cy}a$r $r 0 1 0 ${2 * r} 0a$r $r 0 1 0 ${-2 * r} 0z"

    private fun box(x: Float, y: Float, w: Float, h: Float, r: Float) =
        "M${x + r} ${y}h${w - 2 * r}a$r $r 0 0 1 $r ${r}v${h - 2 * r}a$r $r 0 0 1 ${-r} ${r}" +
            "h${-(w - 2 * r)}a$r $r 0 0 1 ${-r} ${-r}v${-(h - 2 * r)}a$r $r 0 0 1 $r ${-r}z"

    val Sliders by lazy {
        lines(
            "Sliders",
            "M3 6.5h9.6", "M17.4 6.5H21", circle(15f, 6.5f, 2.2f),
            "M3 12h2.6", "M10.4 12H21", circle(8f, 12f, 2.2f),
            "M3 17.5h9.6", "M17.4 17.5H21", circle(15f, 17.5f, 2.2f),
        )
    }
    val Keyboard by lazy {
        lines(
            "Keyboard", box(2.5f, 5.5f, 19f, 13f, 2.5f), "M8.5 15.2h7",
            "M6.3 9h.01", "M9.2 9h.01", "M12 9h.01", "M14.8 9h.01", "M17.7 9h.01",
            "M6.3 12h.01", "M9.2 12h.01", "M12 12h.01", "M14.8 12h.01", "M17.7 12h.01",
        )
    }
    val KeyboardDown by lazy {
        lines(
            "KeyboardDown", box(2.5f, 3f, 19f, 12.5f, 2.5f), "M8.5 12.4h7", "M9.5 19l2.5 2.2L14.5 19",
            "M6.3 6.4h.01", "M9.2 6.4h.01", "M12 6.4h.01", "M14.8 6.4h.01", "M17.7 6.4h.01",
            "M6.3 9.4h.01", "M9.2 9.4h.01", "M12 9.4h.01", "M14.8 9.4h.01", "M17.7 9.4h.01",
        )
    }
    val Desktop by lazy {
        lines("Desktop", box(2.5f, 4.5f, 19f, 15f, 2.5f), "M2.5 8.3h19", filled = box(6f, 14f, 12f, 2.8f, 1f))
    }
    val Windows by lazy {
        lines(
            "Windows",
            box(2.5f, 5f, 10.5f, 6.5f, 1.6f), box(4.5f, 14.5f, 8.5f, 5f, 1.6f), box(16f, 5f, 5.5f, 14.5f, 1.6f),
        )
    }
    val Power by lazy { lines("Power", "M12 3v8.5", "M7.3 6.2a8 8 0 1 0 9.4 0") }
    val Rotate by lazy {
        lines(
            "Rotate", box(5f, 8f, 14f, 8f, 1.8f),
            "M12 3.2h5.5a3 3 0 0 1 3 3", "M14 1.3l-2 1.9 2 1.9",
            "M12 20.8H6.500a3 3 0 0 1-3-3", "M10 22.7l2-1.9-2-1.9",
        )
    }
    val Sound by lazy {
        lines("Sound", "M4 9.500v5h3.500l4.500 4v-13l-4.500 4z", "M15.300 9a4.500 4.500 0 0 1 0 6", "M18 6.300a8.200 8.200 0 0 1 0 11.400")
    }
    val SoundOff by lazy { lines("SoundOff", "M4 9.500v5h3.500l4.500 4v-13l-4.500 4z", "M16 9.500l5 5", "M21 9.500l-5 5") }
    val Eye by lazy {
        lines("Eye", "M2.500 12s3.500-6.500 9.500-6.500 9.500 6.500 9.500 6.500-3.500 6.500-9.500 6.500S2.500 12 2.500 12z", circle(12f, 12f, 2.8f))
    }
    val SmallWindow by lazy {
        lines("SmallWindow", "M10.500 19H5a2.500 2.500 0 0 1-2.500-2.500v-9A2.500 2.500 0 0 1 5 5h14a2.500 2.500 0 0 1 2.500 2.500v3", box(13.5f, 13.5f, 8f, 5.5f, 1.4f))
    }
    val Expand by lazy { lines("Expand", "M14 4h6v6", "M20 4l-6.500 6.500", "M10 20H4v-6", "M4 20l6.500-6.500") }
    val Shrink by lazy { lines("Shrink", "M20 10h-6V4", "M14 10l6.500-6.500", "M4 14h6v6", "M10 14l-6.500 6.500") }
    val Refresh by lazy { lines("Refresh", "M19.700 13.500A8 8 0 1 1 18 6.700L20 8.700", "M20.200 4v4.900h-4.900") }
    val ShieldOk by lazy { lines("ShieldOk", "M12 3l7.500 2.800v5.400c0 4.600-3.200 8.200-7.500 9.800-4.300-1.600-7.500-5.200-7.500-9.800V5.800z", "M8.700 11.900l2.400 2.400 4.300-4.600") }
    val ShieldAlert by lazy { lines("ShieldAlert", "M12 3l7.500 2.800v5.400c0 4.600-3.200 8.200-7.500 9.800-4.300-1.600-7.500-5.200-7.500-9.800V5.800z", "M12 8v4.700", "M12 15.700h.01") }
    val Next by lazy { lines("Next", "M9.500 6l6 6-6 6") }
    val Back by lazy { lines("Back", "M14.500 6l-6 6 6 6") }
    val Arrow by lazy { lines("Arrow", "M4 12h15.500", "M13 5.500l6.500 6.500-6.500 6.500") }
    val Touch by lazy {
        lines(
            "Touch", "M9 13.500V6a1.700 1.700 0 0 1 3.400 0v5l5 1.100a2.200 2.200 0 0 1 1.700 2.500l-.600 3.700a3.200 3.200 0 0 1-3.200 2.700h-2.800" +
                "a3.200 3.200 0 0 1-2.600-1.300L5.800 14.900a1.500 1.500 0 0 1 2.200-2z", "M6.300 7.800a4.700 4.700 0 0 1 8.800-3.200",
        )
    }
    val Pointer by lazy { lines("Pointer", "M5.500 4l13.500 5.700-5.700 2.100-2.200 5.700z", "M13.300 13.200l4.700 5.300") }

    /** This screen beside the computer's. */
    val Beside by lazy { lines("Beside", box(2.5f, 5.5f, 10.5f, 13f, 2f), box(15.5f, 7.5f, 6f, 9f, 1.6f)) }
    val Up by lazy { lines("Up", "M6 14.500l6-6 6 6") }
}

@Composable
fun SessionIcon(icon: ImageVector, tint: Color, size: Dp, modifier: Modifier = Modifier, label: String? = null) {
    androidx.compose.foundation.Image(
        imageVector = icon,
        contentDescription = label,
        colorFilter = ColorFilter.tint(tint),
        modifier = modifier.size(size),
    )
}
