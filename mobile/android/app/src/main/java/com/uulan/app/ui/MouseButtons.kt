package com.uulan.app.ui

import android.animation.ValueAnimator
import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RectF
import android.view.Choreographer
import android.view.HapticFeedbackConstants
import android.view.MotionEvent
import android.view.View
import android.view.animation.OvershootInterpolator
import com.uulan.app.core.UulanNative
import com.uulan.app.input.WheelPull
import kotlin.math.hypot
import kotlin.math.min

/*
 * The on-screen mouse buttons of 鼠标指针 mode. They are Android views inside SessionSurfaceView, not
 * Compose: only that way does the system hand each finger to the view it is on, so that one thumb can
 * hold the left button while another finger moves the pointer.
 */

private const val BLUE = 0xFF6BA6FF.toInt()
private const val RIM = 0x47FFFFFF
private const val GROUND = 0x8C595959.toInt()
private const val GROUND_PRESSED = 0xB3BFBFBF.toInt()

/** One mouse button: down while a finger is on it. A finger that slides off drags the pointer along. */
@SuppressLint("ViewConstructor")
class MouseButtonView(
    context: Context,
    private val button: Int,
    private val onButton: (button: Int, down: Boolean) -> Unit,
    private val onMove: (dx: Float, dy: Float, dtMs: Long) -> Unit,
) : View(context) {
    var haptic = true

    private val density = resources.displayMetrics.density
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val body = Path()
    private val box = RectF()

    private var down = false
    private var sliding = false
    private var downX = 0f
    private var downY = 0f
    private var lastX = 0f
    private var lastY = 0f
    private var lastTime = 0L

    init {
        contentDescription = when (button) {
            UulanNative.BUTTON_LEFT -> "鼠标左键"
            UulanNative.BUTTON_RIGHT -> "鼠标右键"
            else -> "鼠标中键"
        }
        // For a screen reader; a finger's touches are handled below.
        setOnClickListener {
            onButton(button, true)
            onButton(button, false)
        }
    }

    /** A real mouse moves on over this button. */
    override fun onHoverEvent(event: MotionEvent): Boolean = false

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                down = true
                sliding = false
                downX = event.x
                downY = event.y
                lastX = downX
                lastY = downY
                lastTime = event.eventTime
                if (haptic) performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
                onButton(button, true)
                invalidate()
            }
            MotionEvent.ACTION_MOVE -> if (down) {
                // A thumb that only presses never sits quite still.
                if (!sliding && hypot(event.x - downX, event.y - downY) >= 10f * density) sliding = true
                if (sliding) {
                    onMove(event.x - lastX, event.y - lastY, (event.eventTime - lastTime).coerceAtLeast(1L))
                }
                lastX = event.x
                lastY = event.y
                lastTime = event.eventTime
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> release()
        }
        return true
    }

    private fun release() {
        if (!down) return
        down = false
        onButton(button, false)
        invalidate()
    }

    override fun onVisibilityChanged(changedView: View, visibility: Int) {
        super.onVisibilityChanged(changedView, visibility)
        if (visibility != VISIBLE) release()
    }

    override fun onDetachedFromWindow() {
        release()
        super.onDetachedFromWindow()
    }

    override fun onDraw(canvas: Canvas) {
        val cx = width / 2f
        val cy = height / 2f
        val r = min(width, height) / 2f - density
        paint.style = Paint.Style.FILL
        paint.color = if (down) GROUND_PRESSED else GROUND
        canvas.drawCircle(cx, cy, r, paint)
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = 0.75f * density
        paint.color = RIM
        canvas.drawCircle(cx, cy, r, paint)

        // A mouse seen from above, with the part this button stands for in blue.
        val w = 16f * density
        val h = 23f * density
        box.set(cx - w / 2, cy - h / 2, cx + w / 2, cy + h / 2)
        body.rewind()
        body.addRoundRect(box, w / 2, w / 2, Path.Direction.CW)
        val split = box.top + h * 0.42f
        paint.style = Paint.Style.FILL
        paint.color = BLUE
        if (button == UulanNative.BUTTON_LEFT || button == UulanNative.BUTTON_RIGHT) {
            val saved = canvas.save()
            canvas.clipPath(body)
            val left = if (button == UulanNative.BUTTON_LEFT) box.left else cx
            canvas.drawRect(left, box.top, left + w / 2, split, paint)
            canvas.restoreToCount(saved)
        }
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = 1.4f * density
        paint.color = Color.WHITE
        canvas.drawPath(body, paint)
        canvas.drawLine(box.left, split, box.right, split, paint)
        canvas.drawLine(cx, box.top, cx, split, paint)
        if (button == UulanNative.BUTTON_MIDDLE) {
            paint.style = Paint.Style.FILL
            paint.color = BLUE
            val ww = w * 0.36f
            box.set(cx - ww / 2, cy - h / 2 + h * 0.12f, cx + ww / 2, cy - h / 2 + h * 0.38f)
            canvas.drawRoundRect(box, ww / 2, ww / 2, paint)
        }
    }
}

/** A wheel that springs back: held up or down it scrolls, the further the faster. */
@SuppressLint("ViewConstructor")
class MouseWheelView(context: Context, private val onWheel: (Int) -> Unit) : View(context), Choreographer.FrameCallback {
    private val density = resources.displayMetrics.density
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val arrow = Path()
    private val box = RectF()

    private val wheel = WheelPull()
    private var shown = 0f
    private var held = false
    private var downY = 0f
    private var lastNanos = 0L
    private val spring = ValueAnimator().apply {
        duration = 220
        interpolator = OvershootInterpolator(1.2f)
        addUpdateListener {
            shown = it.animatedValue as Float
            invalidate()
        }
    }

    init {
        contentDescription = "鼠标滚轮"
    }

    private val knob get() = 40f * density
    private val travel get() = (height - knob) / 2f - 3f * density

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                spring.cancel()
                held = true
                downY = event.y
                lastNanos = 0L
                wheel.start()
                Choreographer.getInstance().postFrameCallback(this)
            }
            MotionEvent.ACTION_MOVE -> if (held) {
                wheel.pull = ((event.y - downY) / travel.coerceAtLeast(1f)).coerceIn(-1f, 1f)
                shown = wheel.pull
                invalidate()
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> release()
        }
        return true
    }

    private fun release() {
        if (!held) return
        held = false
        wheel.start()
        Choreographer.getInstance().removeFrameCallback(this)
        spring.setFloatValues(shown, 0f)
        spring.start()
    }

    override fun doFrame(frameTimeNanos: Long) {
        if (!held) return
        val dt = if (lastNanos == 0L) 0f else ((frameTimeNanos - lastNanos) / 1e9f).coerceIn(0f, 0.1f)
        lastNanos = frameTimeNanos
        val units = wheel.tick(dt)
        if (units != 0) onWheel(units)
        Choreographer.getInstance().postFrameCallback(this)
    }

    override fun onVisibilityChanged(changedView: View, visibility: Int) {
        super.onVisibilityChanged(changedView, visibility)
        if (visibility != VISIBLE) release()
    }

    override fun onDetachedFromWindow() {
        release()
        super.onDetachedFromWindow()
    }

    override fun onDraw(canvas: Canvas) {
        val r = width / 2f
        box.set(density, density, width - density, height - density)
        paint.style = Paint.Style.FILL
        paint.color = GROUND
        canvas.drawRoundRect(box, r, r, paint)
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = 0.75f * density
        paint.color = RIM
        canvas.drawRoundRect(box, r, r, paint)

        val cy = height / 2f + shown * travel
        val inset = 2.5f * density
        box.set(inset, cy - knob / 2, width - inset, cy + knob / 2)
        paint.style = Paint.Style.FILL
        paint.color = 0xEBFFFFFF.toInt()
        canvas.drawRoundRect(box, r, r, paint)
        paint.color = 0xFF595959.toInt()
        canvas.drawCircle(r, cy, 2f * density, paint)
        for (dir in intArrayOf(-1, 1)) {
            val tip = cy + dir * 13f * density
            val base = cy + dir * 8f * density
            arrow.rewind()
            arrow.moveTo(r, tip)
            arrow.lineTo(r - 4f * density, base)
            arrow.lineTo(r + 4f * density, base)
            arrow.close()
            canvas.drawPath(arrow, paint)
        }
    }
}
