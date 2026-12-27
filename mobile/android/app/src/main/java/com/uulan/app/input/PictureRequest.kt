package com.uulan.app.input

import kotlin.math.min
import kotlin.math.roundToInt

/**
 * How many pixels to ask the host for. It sends the smallest stream that fills what is asked and never
 * more than its screen has. The view's own pixels alone gave an upright phone a 1080-wide picture, which
 * a zoom then enlarged to a blur: the zoom counts too.
 */
object PictureRequest {
    /** After the fingers have left: each new size starts the stream over with a keyframe. */
    const val SHARPER_AFTER_MS = 200L

    /** Less detail only after a while, as one often zooms back in. */
    const val COARSER_AFTER_MS = 1500L

    private const val STEPS = 24

    /**
     * The view's pixels times the zoom, or as far towards that as this phone can decode in time.
     * [screenWidth] x [screenHeight] is the host's display (0: not known yet); [decodes] says whether a
     * stream of that size is fine. Never less than the view itself, which needs no more than ever.
     */
    fun size(
        viewWidth: Int,
        viewHeight: Int,
        zoom: Float,
        screenWidth: Int = 0,
        screenHeight: Int = 0,
        decodes: (Int, Int) -> Boolean = { _, _ -> true },
    ): Pair<Int, Int> {
        if (viewWidth <= 0 || viewHeight <= 0) return 0 to 0
        val wanted = zoom.coerceAtLeast(1f)
        val scale = if (screenWidth <= 0 || screenHeight <= 0 || wanted <= 1f) {
            wanted
        } else {
            (0..STEPS).asSequence()
                .map { wanted + (1f - wanted) * it / STEPS }
                .firstOrNull { k ->
                    val (w, h) = stream(viewWidth * k, viewHeight * k, screenWidth, screenHeight)
                    decodes(w, h)
                } ?: 1f
        }
        // (The message has 16 bits for each.)
        val k = min(scale, MAX_SIDE / maxOf(viewWidth, viewHeight).toFloat())
        return (viewWidth * k).roundToInt() to (viewHeight * k).roundToInt()
    }

    /** The stream the host makes of a request, even in both directions. */
    private fun stream(vw: Float, vh: Float, screenWidth: Int, screenHeight: Int): Pair<Int, Int> {
        val s = minOf(1f, vw / screenWidth, vh / screenHeight)
        return ((screenWidth * s / 2f).roundToInt() * 2) to ((screenHeight * s / 2f).roundToInt() * 2)
    }

    private const val MAX_SIDE = 65535f
}
