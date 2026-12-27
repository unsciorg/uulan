package com.uulan.app.input

import com.uulan.app.core.UulanNative
import com.uulan.app.model.TouchMode
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min

/**
 * Pure, testable touch gesture state machine supporting:
 * - **Trackpad mode** (default): single-finger move moves remote pointer with velocity gain;
 *   single-finger tap = left click; long-press (hold still for [LONG_PRESS_MS]) or
 *   double-tap-and-hold = left-button drag;
 *   two-finger tap = right click; three-finger tap = middle click;
 *   two-finger swipe = vertical/horizontal scroll; two-finger pinch = zoom & pan.
 * - **Direct touch mode**: single-finger tap = left click at finger location;
 *   single-finger drag = left-button drag (or pans picture when zoomed > 1x);
 *   long-press = right click (or drag after hold when zoomed);
 *   two-finger pinch/drag = zoom & pan; two-finger swipe = scroll.
 * - **Only watching** ([viewOnly]): one finger pans a zoomed picture, two zoom it; nothing else happens.
 */
class TouchGestureStateMachine(
    private val layout: PictureLayout,
    private val density: Float,
    private val touchSlop: Float,
    private val sink: InputSink,
) {
    interface InputSink {
        fun movePointer(xNorm: Float, yNorm: Float)
        fun moveRelative(dx: Int, dy: Int)
        fun mouseButton(button: Int, down: Boolean, xNorm: Float, yNorm: Float, here: Boolean)
        fun scroll(dx: Int, dy: Int)
        fun onLayoutChanged()
        fun onHaptic()
    }

    var mode: TouchMode = TouchMode.Trackpad
    var sensitivity: Float = 1.0f
    var naturalScroll: Boolean = true
    var relativeMode: Boolean = false
    var viewOnly: Boolean = false

    var pointerX: Float = 0.5f
    var pointerY: Float = 0.5f

    private var downTime = 0L
    private var downX = 0f
    private var downY = 0f
    private var lastX = 0f
    private var lastY = 0f
    private var lastTime = 0L
    private var fingers = 0
    private var maxFingers = 0
    private var moved = false
    private var dragging = false
    private var leftDown = false
    private var panTouch = false
    private var held = false
    private var longPressFired = false

    private enum class TwoFingerIntent { Undecided, Scroll, Pinch }

    private var pinchStart = 0f
    private var zoomStart = 1f
    private var twoStartX = 0f
    private var twoStartY = 0f
    private var twoFingerIntent = TwoFingerIntent.Undecided
    private var pinchAnchorSpread = 0f
    private var pinchAnchorZoom = 1f
    private var pinchAnchorX = 0f
    private var pinchAnchorY = 0f
    private var pinchAnchorPanX = 0f
    private var pinchAnchorPanY = 0f
    private var wheelRestY = 0f
    private var wheelRestX = 0f
    private var lastTapTime = 0L
    private var deltaRestX = 0f
    private var deltaRestY = 0f

    fun onDown(x: Float, y: Float, uptimeMs: Long) {
        downTime = uptimeMs
        downX = x
        downY = y
        lastX = x
        lastY = y
        lastTime = uptimeMs
        fingers = 1
        maxFingers = 1
        moved = false
        dragging = false
        held = false
        longPressFired = false
        twoFingerIntent = TwoFingerIntent.Undecided
        panTouch = pansWithOneFinger()

        if (viewOnly) return
        if (mode == TouchMode.Trackpad && uptimeMs - lastTapTime < DOUBLE_TAP_MS) {
            dragging = true
            setLeftDown(true, pointerX, pointerY)
        } else if (mode == TouchMode.Direct && !relativeMode && !panTouch) {
            val (rx, ry) = layout.toRemote(x, y)
            pointerX = rx
            pointerY = ry
            sink.movePointer(rx, ry)
        }
    }

    private fun pansWithOneFinger(): Boolean =
        layout.movable() && (viewOnly || (mode == TouchMode.Direct && !relativeMode))

    fun onPointerDown(
        pointerCount: Int,
        x0: Float,
        y0: Float,
        x1: Float,
        y1: Float,
        uptimeMs: Long,
    ) {
        fingers = pointerCount
        maxFingers = max(maxFingers, pointerCount)
        if (pointerCount == 2) {
            if (leftDown && !dragging) setLeftDown(false, pointerX, pointerY)
            held = false
            twoFingerIntent = TwoFingerIntent.Undecided
            pinchStart = hypot(x0 - x1, y0 - y1)
            zoomStart = layout.zoom
            twoStartX = (x0 + x1) / 2f
            twoStartY = (y0 + y1) / 2f
            pinchAnchorSpread = pinchStart
            pinchAnchorZoom = zoomStart
            pinchAnchorX = twoStartX
            pinchAnchorY = twoStartY
            pinchAnchorPanX = layout.panX
            pinchAnchorPanY = layout.panY
            lastX = twoStartX
            lastY = twoStartY
            lastTime = uptimeMs
            wheelRestX = 0f
            wheelRestY = 0f
        }
    }

    fun onLongPress() {
        if (viewOnly || moved || fingers != 1 || longPressFired) return
        longPressFired = true
        sink.onHaptic()
        if (panTouch) {
            held = true
            return
        }
        if (mode == TouchMode.Direct && !relativeMode) {
            val (rx, ry) = layout.toRemote(downX, downY)
            pointerX = rx
            pointerY = ry
            sink.movePointer(rx, ry)
            clickButton(UulanNative.BUTTON_RIGHT, rx, ry)
            moved = true
        } else {
            dragging = true
            moved = true
            setLeftDown(true, pointerX, pointerY)
        }
    }

    fun onSingleMove(x: Float, y: Float, uptimeMs: Long) {
        if (fingers != 1) return
        if (!moved && hypot(x - downX, y - downY) > touchSlop) {
            moved = true
            when {
                panTouch && !held -> {
                    lastX = downX
                    lastY = downY
                }
                viewOnly -> Unit
                panTouch && held -> {
                    val (rx, ry) = layout.toRemote(downX, downY)
                    pointerX = rx
                    pointerY = ry
                    sink.movePointer(rx, ry)
                    setLeftDown(true, rx, ry)
                }
                mode == TouchMode.Direct && !leftDown && !relativeMode -> {
                    setLeftDown(true, pointerX, pointerY)
                }
            }
        }
        if (moved) {
            val dt = max(1L, uptimeMs - lastTime)
            when {
                panTouch && !held -> {
                    layout.panX += (x - lastX)
                    layout.panY += (y - lastY)
                    layout.clampPan()
                    sink.onLayoutChanged()
                }
                viewOnly -> Unit
                relativeMode -> {
                    val scale = sensitivity / max(1f, density) * COUNTS_PER_DP
                    sendDelta((x - lastX) * scale, (y - lastY) * scale)
                }
                mode == TouchMode.Direct -> {
                    val (rx, ry) = layout.toRemote(x, y)
                    pointerX = rx
                    pointerY = ry
                    sink.movePointer(rx, ry)
                }
                else -> {
                    val s = layout.shown()
                    if (s.width > 0f && s.height > 0f) {
                        val speed = hypot(x - lastX, y - lastY) / max(1f, density) / dt
                        val gain = touchpadGain(speed) * sensitivity
                        pointerX = (pointerX + (x - lastX) / s.width * gain).coerceIn(0f, 1f)
                        pointerY = (pointerY + (y - lastY) / s.height * gain).coerceIn(0f, 1f)
                        sink.movePointer(pointerX, pointerY)
                    }
                }
            }
        }
        lastX = x
        lastY = y
        lastTime = uptimeMs
    }

    fun onTwoFingerMove(x0: Float, y0: Float, x1: Float, y1: Float, uptimeMs: Long) {
        if (fingers < 2) return
        val cx = (x0 + x1) / 2f
        val cy = (y0 + y1) / 2f
        val spread = hypot(x0 - x1, y0 - y1)
        val ratio = spread / max(1f, pinchStart)
        val spreadDelta = abs(spread - pinchStart)
        val centerMove = hypot(cx - twoStartX, cy - twoStartY)
        val minPinchPx = max(touchSlop * 2.5f, 24f * max(1f, density))
        val minScrollPx = max(touchSlop * 1.25f, 10f * max(1f, density))

        if (twoFingerIntent == TwoFingerIntent.Undecided) {
            when {
                spreadDelta >= minPinchPx && abs(ratio - 1f) >= 0.16f && spreadDelta >= centerMove * 0.7f -> {
                    twoFingerIntent = TwoFingerIntent.Pinch
                    pinchAnchorSpread = spread
                    pinchAnchorZoom = layout.zoom
                    pinchAnchorX = cx
                    pinchAnchorY = cy
                    pinchAnchorPanX = layout.panX
                    pinchAnchorPanY = layout.panY
                }
                centerMove >= minScrollPx && spreadDelta < centerMove * 0.65f -> {
                    if (layout.zoom > 1.01f || viewOnly) {
                        twoFingerIntent = TwoFingerIntent.Pinch
                        pinchAnchorSpread = spread
                        pinchAnchorZoom = layout.zoom
                        pinchAnchorX = cx
                        pinchAnchorY = cy
                        pinchAnchorPanX = layout.panX
                        pinchAnchorPanY = layout.panY
                    } else {
                        twoFingerIntent = TwoFingerIntent.Scroll
                    }
                }
            }
        }

        when (twoFingerIntent) {
            TwoFingerIntent.Pinch -> {
                moved = true
                val anchorRatio = spread / max(1f, pinchAnchorSpread)
                layout.zoom = pinchAnchorZoom * anchorRatio
                layout.panX = pinchAnchorPanX + (cx - pinchAnchorX)
                layout.panY = pinchAnchorPanY + (cy - pinchAnchorY)
                layout.clampPan()
                sink.onLayoutChanged()
            }
            TwoFingerIntent.Scroll -> {
                moved = true
                val rawDx = cx - lastX
                val rawDy = cy - lastY
                val absDx = abs(rawDx)
                val absDy = abs(rawDy)
                val dx = if (absDy > absDx * 2.5f) 0f else rawDx
                val dy = if (absDx > absDy * 2.5f) 0f else rawDy
                val dt = max(1L, uptimeMs - lastTime)
                val speedY = abs(dy) / max(1f, density) / dt
                val dir = if (naturalScroll) 1f else -1f
                wheelRestY += dir * dy / (40f * max(1f, density)) * 120f * scrollBoost(speedY)
                wheelRestX -= dir * dx / (40f * max(1f, density)) * 120f
                val ny = wheelRestY.toInt()
                val nx = wheelRestX.toInt()
                if (ny != 0 || nx != 0) {
                    wheelRestY -= ny
                    wheelRestX -= nx
                    sink.scroll(nx, ny)
                }
            }
            TwoFingerIntent.Undecided -> Unit
        }
        lastX = cx
        lastY = cy
        lastTime = uptimeMs
    }

    fun onPointerUp(remainingFingers: Int, stayX: Float, stayY: Float, uptimeMs: Long) {
        fingers = remainingFingers
        if (remainingFingers < 2) {
            twoFingerIntent = TwoFingerIntent.Undecided
        }
        if (remainingFingers == 1) {
            lastX = stayX
            lastY = stayY
            downX = stayX
            downY = stayY
            lastTime = uptimeMs
            panTouch = pansWithOneFinger()
        }
    }

    fun onUp(x: Float, y: Float, uptimeMs: Long, isCancel: Boolean) {
        val quick = uptimeMs - downTime < MULTI_FINGER_TAP_MS
        if (viewOnly) {
            // Nothing to click.
        } else if (!isCancel && maxFingers == 3 && quick && !moved) {
            clickButton(UulanNative.BUTTON_MIDDLE, pointerX, pointerY)
        } else if (!isCancel && maxFingers == 2 && quick && !moved) {
            clickButton(UulanNative.BUTTON_RIGHT, pointerX, pointerY)
        } else if (maxFingers == 1) {
            if (leftDown) {
                setLeftDown(false, pointerX, pointerY)
            } else if (!moved && !isCancel) {
                if (mode == TouchMode.Direct && !relativeMode) {
                    val (rx, ry) = layout.toRemote(x, y)
                    pointerX = rx
                    pointerY = ry
                    sink.movePointer(rx, ry)
                }
                if (held) {
                    clickButton(UulanNative.BUTTON_RIGHT, pointerX, pointerY)
                } else if (!longPressFired) {
                    clickButton(UulanNative.BUTTON_LEFT, pointerX, pointerY)
                    lastTapTime = uptimeMs
                }
            }
        }
        if (leftDown) setLeftDown(false, pointerX, pointerY)
        fingers = 0
        dragging = false
        held = false
        twoFingerIntent = TwoFingerIntent.Undecided
    }

    fun nudgeRelativeOrPointer(dxPx: Float, dyPx: Float, dtMs: Long) {
        if (relativeMode) {
            val scale = sensitivity / max(1f, density) * COUNTS_PER_DP
            sendDelta(dxPx * scale, dyPx * scale)
            return
        }
        val s = layout.shown()
        if (s.width <= 0f || s.height <= 0f) return
        val speed = hypot(dxPx, dyPx) / max(1f, density) / max(1L, dtMs)
        val gain = touchpadGain(speed) * sensitivity
        pointerX = (pointerX + dxPx / s.width * gain).coerceIn(0f, 1f)
        pointerY = (pointerY + dyPx / s.height * gain).coerceIn(0f, 1f)
        sink.movePointer(pointerX, pointerY)
    }

    private fun setLeftDown(down: Boolean, xNorm: Float, yNorm: Float) {
        leftDown = down
        sink.mouseButton(UulanNative.BUTTON_LEFT, down, xNorm, yNorm, relativeMode)
    }

    private fun clickButton(button: Int, xNorm: Float, yNorm: Float) {
        sink.mouseButton(button, true, xNorm, yNorm, relativeMode)
        sink.mouseButton(button, false, xNorm, yNorm, relativeMode)
    }

    private fun sendDelta(dx: Float, dy: Float) {
        deltaRestX += dx
        deltaRestY += dy
        val ix = deltaRestX.toInt()
        val iy = deltaRestY.toInt()
        if (ix != 0 || iy != 0) {
            deltaRestX -= ix
            deltaRestY -= iy
            sink.moveRelative(ix, iy)
        }
    }

    companion object {
        const val LONG_PRESS_MS = 500L
        const val DOUBLE_TAP_MS = 300L
        const val MULTI_FINGER_TAP_MS = 260L
        const val COUNTS_PER_DP = 1.8f

        fun touchpadGain(speedDpPerMs: Float): Float = 0.55f + min(1.05f, speedDpPerMs * 0.65f)

        fun scrollBoost(speedDpPerMs: Float): Float = when {
            speedDpPerMs < 0.6f -> 1f
            speedDpPerMs < 1.2f -> 2f
            else -> 3f
        }
    }
}
