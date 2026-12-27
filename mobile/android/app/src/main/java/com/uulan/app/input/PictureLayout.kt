package com.uulan.app.input

import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min

data class Area(val left: Float, val top: Float, val width: Float, val height: Float)

/**
 * Computes fitted, zoomed (1x up to [maxZoom]), and panned video geometry within the view,
 * and maps screen coordinates `(x, y)` <-> remote normalized coordinates `(0..1, 0..1)` / `(0..65535)`.
 */
class PictureLayout {
    var viewWidth: Int = 0
    var viewHeight: Int = 0
    var pictureWidth: Int = 0
    var pictureHeight: Int = 0
    var zoom: Float = 1f
        set(value) {
            field = value.coerceIn(MIN_ZOOM, maxZoom())
        }
    var panX: Float = 0f
    var panY: Float = 0f
    var coveredBottom: Float = 0f
    var coveredRight: Float = 0f

    val zoomed: Boolean get() = zoom > 1.02f

    /** The zoom at which the picture covers the whole view, with no black left. */
    fun fillZoom(): Float {
        val f = fitted()
        if (f.width <= 0f || f.height <= 0f) return 1f
        return max(1f, max(viewWidth / f.width, viewHeight / f.height))
    }

    /** 4x, or what it takes to fill the view (an upright phone and a wide screen). */
    fun maxZoom(): Float = min(MAX_FILL_ZOOM, max(MAX_ZOOM, fillZoom()))

    private fun openWidth(): Float = (viewWidth - coveredRight.coerceIn(0f, viewWidth.toFloat())).coerceAtLeast(1f)
    private fun openHeight(): Float = (viewHeight - coveredBottom.coerceIn(0f, viewHeight.toFloat())).coerceAtLeast(1f)

    fun fitted(): Area {
        if (viewWidth <= 0 || viewHeight <= 0) return Area(0f, 0f, 0f, 0f)
        val pw = if (pictureWidth > 0) pictureWidth.toFloat() else 16f
        val ph = if (pictureHeight > 0) pictureHeight.toFloat() else 9f
        val scale = min(viewWidth / pw, viewHeight / ph)
        val w = pw * scale
        val h = ph * scale
        val centeredX = (viewWidth - w) / 2f
        val left = if (coveredRight > 0f) {
            min(centeredX, max(0f, viewWidth - coveredRight - w))
        } else {
            centeredX
        }
        return Area(left, (viewHeight - h) / 2f, w, h)
    }

    fun shown(): Area {
        val f = fitted()
        val w = f.width * zoom
        val h = f.height * zoom
        return Area(
            left = f.left - (w - f.width) / 2f + panX,
            top = f.top - (h - f.height) / 2f + panY,
            width = w,
            height = h,
        )
    }

    fun clampPan() {
        val f = fitted()
        val w = f.width * zoom
        val h = f.height * zoom
        if (coveredRight <= 0f) {
            val limitX = max(0f, (w - viewWidth) / 2f)
            panX = if (w <= viewWidth) 0f else panX.coerceIn(-limitX, limitX)
        } else {
            val openW = openWidth()
            val centeredLeft = f.left - (w - f.width) / 2f
            val targetLeft = if (w <= openW) {
                min(centeredLeft, max(0f, openW - w))
            } else {
                (centeredLeft + panX).coerceIn(openW - w, 0f)
            }
            panX = targetLeft - centeredLeft
        }
        if (coveredBottom <= 0f) {
            val limitY = max(0f, (h - viewHeight) / 2f)
            panY = if (h <= viewHeight) 0f else panY.coerceIn(-limitY, limitY)
            return
        }
        val open = openHeight()
        val centred = (viewHeight - h) / 2f
        val top = if (h <= open) min(centred, open - h) else (centred + panY).coerceIn(open - h, 0f)
        panY = top - centred
    }

    fun movable(): Boolean {
        val f = fitted()
        return f.width * zoom > openWidth() + 0.5f || f.height * zoom > openHeight() + 0.5f
    }

    /**
     * Moves the picture just enough to keep a spot of it (0..1 both ways), with [margin] around it,
     * in the part of the view nothing lies over. Returns whether it moved.
     */
    fun bringIntoSight(fx: Float, fy: Float, margin: Float): Boolean {
        val s = shown()
        if (s.width <= 0f || s.height <= 0f) return false
        val x = s.left + fx.coerceIn(0f, 1f) * s.width
        val y = s.top + fy.coerceIn(0f, 1f) * s.height
        val mx = min(margin, openWidth() / 4f)
        val my = min(margin, openHeight() / 4f)
        val beforeX = panX
        val beforeY = panY
        panX += max(mx - x, 0f) + min(openWidth() - mx - x, 0f)
        panY += max(my - y, 0f) + min(openHeight() - my - y, 0f)
        clampPan()
        return panX != beforeX || panY != beforeY
    }

    fun centre(): Pair<Float, Float> {
        val s = shown()
        if (s.width <= 0f || s.height <= 0f) return 0.5f to 0.5f
        return ((viewWidth / 2f - s.left) / s.width).coerceIn(0f, 1f) to
            ((viewHeight / 2f - s.top) / s.height).coerceIn(0f, 1f)
    }

    /** Zooms with a spot of the picture in the middle of the part nothing lies over. */
    fun zoomAt(targetZoom: Float, cx: Float, cy: Float) {
        zoom = targetZoom
        val f = fitted()
        panX = f.width * zoom * (0.5f - cx.coerceIn(0f, 1f)) + (openWidth() / 2f - (f.left + f.width / 2f))
        panY = f.height * zoom * (0.5f - cy.coerceIn(0f, 1f)) + (openHeight() / 2f - (f.top + f.height / 2f))
        clampPan()
    }

    /**
     * The view got another size (turned, a small window). A zoomed picture keeps its size on the glass,
     * around the same spot, instead of a zoom that meant something else in the old shape.
     */
    fun resize(width: Int, height: Int) {
        val seen = if (zoomed && viewWidth > 0 && viewHeight > 0) centre() else null
        val oldWidth = shown().width
        viewWidth = width
        viewHeight = height
        if (seen == null) {
            zoom = zoom
            clampPan()
            return
        }
        val next = oldWidth / max(1f, fitted().width)
        zoomAt(if (next < 1.04f) 1f else next, seen.first, seen.second)
    }

    /** The stream has another size: the same picture sharper or coarser, or another display's. */
    fun takePicture(width: Int, height: Int) {
        val old = if (pictureHeight > 0) pictureWidth.toFloat() / pictureHeight else 0f
        val sameShape = abs(width.toFloat() / height - old) < 0.03f
        pictureWidth = width
        pictureHeight = height
        // A zoom made for another display's shape means nothing here.
        if (!sameShape) showWhole()
        clampPan()
    }

    fun showWhole() {
        zoom = 1f
        panX = 0f
        panY = 0f
        clampPan()
    }

    fun toRemote(x: Float, y: Float): Pair<Float, Float> {
        val s = shown()
        if (s.width <= 0f || s.height <= 0f) return 0.5f to 0.5f
        val rx = ((x - s.left) / s.width).coerceIn(0f, 1f)
        val ry = ((y - s.top) / s.height).coerceIn(0f, 1f)
        return rx to ry
    }

    fun toRemoteU16(x: Float, y: Float): Pair<Int, Int> {
        val (rx, ry) = toRemote(x, y)
        return normalizedToU16(rx) to normalizedToU16(ry)
    }

    fun placement(): Area {
        if (viewWidth <= 0 || viewHeight <= 0) return Area(0f, 0f, 1f, 1f)
        val s = shown()
        return Area(s.left / viewWidth, s.top / viewHeight, s.width / viewWidth, s.height / viewHeight)
    }

    companion object {
        const val MIN_ZOOM = 1f
        const val MAX_ZOOM = 4f
        private const val MAX_FILL_ZOOM = 8f

        fun normalizedToU16(v: Float): Int = (v.coerceIn(0f, 1f) * 65535f).toInt().coerceIn(0, 65535)

        fun corners(p: Area): FloatArray {
            val left = p.left * 2f - 1f
            val right = (p.left + p.width) * 2f - 1f
            val top = 1f - p.top * 2f
            val bottom = 1f - (p.top + p.height) * 2f
            return floatArrayOf(left, bottom, right, bottom, left, top, right, top)
        }
    }
}
