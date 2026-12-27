package com.uulan.app.ui

import android.animation.Animator
import android.animation.AnimatorListenerAdapter
import android.animation.ValueAnimator
import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Rect
import android.graphics.RectF
import android.os.Build
import android.os.SystemClock
import android.text.InputType
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.PointerIcon
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewConfiguration
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import com.uulan.app.core.RemoteCursor
import com.uulan.app.core.SessionEngine
import com.uulan.app.core.UulanNative
import com.uulan.app.input.Keys
import com.uulan.app.input.PictureLayout
import com.uulan.app.input.PictureRequest
import com.uulan.app.input.TouchGestureStateMachine
import com.uulan.app.media.Renderer
import com.uulan.app.media.VideoDecoder
import com.uulan.app.model.TouchMode
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * Combines hardware-decoded [SurfaceView] rendering ([Renderer]), local zero-latency remote cursor overlay,
 * dual-mode touch gesture state machine ([TouchGestureStateMachine]), on-screen mouse buttons,
 * external mouse/touchpad/keyboard capture, and soft-keyboard IME bridge.
 */
class SessionSurfaceView(
    context: Context,
    private val engine: SessionEngine,
) : FrameLayout(context) {
    private val surfaceView = SurfaceView(context)
    private val overlay = CursorOverlay(context)
    private val layout = PictureLayout()
    private val density = resources.displayMetrics.density
    private val mouseButtons = listOf(UulanNative.BUTTON_LEFT, UulanNative.BUTTON_RIGHT, UulanNative.BUTTON_MIDDLE).map {
        MouseButtonView(context, it, ::pressOnScreenButton, ::slideOnScreenButton)
    }
    private val mouseWheel = MouseWheelView(context) { sink.scroll(0, it) }

    private var boundDecoder: VideoDecoder? = null
    private var renderer: Renderer? = null
    private var remoteCursor = RemoteCursor(0, 0, 0, null)
    private var hostIsMac = true
    private var swapCtrlCmd = true
    private var cursorInVideo = false
    private var hapticEnabled = true
    private var gameMode = false
    private var mouseInUse = false
    private var viewOnly = false
    private var frameRate = 120
    private var softKeyboard = false

    private val heldKeys = LinkedHashSet<Int>()
    private var winForMeta = false
    private var metaDown = false
    private var mouseButtonsDown = 0
    private var pressHere = false
    private var secondaryAt = 0L
    private var scrollRestV = 0f
    private var scrollRestH = 0f

    /** The fingers on the picture itself, in the order they came down. */
    private val fingers = ArrayList<Int>()
    private var twoFingers = false
    /** The view and zoom the picture was last asked for at (see PictureRequest). */
    private var requested = Triple(0, 0, 1f)
    private var publishedZoom = 1f
    private var zoomAnimator: ValueAnimator? = null

    var onKeyboardHiddenByHardware: () -> Unit = {}
    /** Something was typed on the soft keyboard: modifiers held for the next key are done. */
    var onTyped: () -> Unit = {}
    var onZoomChanged: (Float) -> Unit = {}

    /** Off on a second screen (副屏) until it is allowed there: touches, mouse and keys here do nothing
     *  but say so ([onHandsOff]). */
    var inputOn = true
        set(on) {
            if (field == on) return
            if (!on) {
                removeCallbacks(longPressRunnable)
                releaseHeldInputs()
            }
            field = on
        }
    var onHandsOff: () -> Unit = {}

    private val sink = object : TouchGestureStateMachine.InputSink {
        override fun movePointer(xNorm: Float, yNorm: Float) {
            engine.sendMouseMove(
                PictureLayout.normalizedToU16(xNorm),
                PictureLayout.normalizedToU16(yNorm),
            )
            followPointer()
            overlay.invalidate()
        }

        override fun moveRelative(dx: Int, dy: Int) {
            engine.sendMouseRelative(dx, dy)
        }

        override fun mouseButton(button: Int, down: Boolean, xNorm: Float, yNorm: Float, here: Boolean) {
            engine.sendMouseButton(
                button,
                down,
                PictureLayout.normalizedToU16(xNorm),
                PictureLayout.normalizedToU16(yNorm),
                here,
            )
        }

        override fun scroll(dx: Int, dy: Int) {
            engine.sendScroll(dx, dy, precise = true)
        }

        override fun onLayoutChanged() {
            layoutPicture()
        }

        override fun onHaptic() {
            if (hapticEnabled) performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
        }
    }

    private val gesture = TouchGestureStateMachine(
        layout = layout,
        density = density,
        touchSlop = ViewConfiguration.get(context).scaledTouchSlop.toFloat(),
        sink = sink,
    )

    private val longPressRunnable = Runnable { gesture.onLongPress() }
    private val requestPictureRunnable = Runnable { requestPicture() }

    init {
        setBackgroundColor(Color.BLACK)
        addView(surfaceView, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
        addView(overlay, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
        val button = (BUTTON_DP * density).roundToInt()
        for (v in mouseButtons) addView(v, LayoutParams(button, button))
        addView(mouseWheel, LayoutParams((WHEEL_WIDTH_DP * density).roundToInt(), (WHEEL_HEIGHT_DP * density).roundToInt()))
        isFocusable = true
        isFocusableInTouchMode = true

        surfaceView.holder.addCallback(object : SurfaceHolder.Callback2 {
            override fun surfaceCreated(holder: SurfaceHolder) {}

            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                renderer?.setWindow(holder.surface, width, height)
                applyFrameRateHint(holder.surface)
            }

            override fun surfaceRedrawNeeded(holder: SurfaceHolder) {
                renderer?.redrawAndWait()
            }

            override fun surfaceRedrawNeededAsync(holder: SurfaceHolder, drawingFinished: Runnable) {
                renderer?.redraw(drawingFinished) ?: drawingFinished.run()
            }

            override fun surfaceDestroyed(holder: SurfaceHolder) {
                renderer?.dropWindow()
            }
        })
    }

    fun attachDecoder(decoder: VideoDecoder?) {
        if (boundDecoder === decoder) return
        renderer?.stop()
        renderer = null
        boundDecoder = decoder
        if (decoder != null) {
            val newRenderer = Renderer(decoder.texture) {
                post {
                    renderer?.stop()
                    renderer = null
                    boundDecoder = null
                    attachDecoder(engine.videoDecoder)
                }
            }
            renderer = newRenderer
            newRenderer.place(layout.placement())
            val holder = surfaceView.holder
            if (holder.surface?.isValid == true) {
                val frame = holder.surfaceFrame
                newRenderer.setWindow(holder.surface, frame.width(), frame.height())
            }
        }
    }

    fun updateSessionProps(
        pictureWidth: Int,
        pictureHeight: Int,
        fps: Int,
        touchMode: TouchMode,
        sensitivity: Float,
        naturalScroll: Boolean,
        haptic: Boolean,
        gameMode: Boolean,
        viewOnly: Boolean,
        showMouseButtons: Boolean,
        cursorInVideo: Boolean,
        hostIsMac: Boolean,
        swapCtrlCmd: Boolean,
        coveredBottomPx: Int,
        coveredRightPx: Int = 0,
    ) {
        if (pictureWidth > 0 && pictureHeight > 0 &&
            (layout.pictureWidth != pictureWidth || layout.pictureHeight != pictureHeight)
        ) {
            layout.takePicture(pictureWidth, pictureHeight)
            layoutPicture()
            zoomSettled()
        }
        if (frameRate != fps && fps > 0) {
            frameRate = fps
            applyFrameRateHint(surfaceView.holder.surface)
        }
        gesture.mode = touchMode
        gesture.sensitivity = sensitivity
        gesture.naturalScroll = naturalScroll
        gesture.relativeMode = gameMode
        this.hapticEnabled = haptic
        gesture.viewOnly = viewOnly
        this.viewOnly = viewOnly
        for (v in mouseButtons) {
            v.haptic = haptic
            v.visibility = if (showMouseButtons) VISIBLE else GONE
        }
        mouseWheel.visibility = if (showMouseButtons) VISIBLE else GONE
        this.cursorInVideo = cursorInVideo
        this.hostIsMac = hostIsMac
        this.swapCtrlCmd = swapCtrlCmd
        if (this.gameMode != gameMode) {
            this.gameMode = gameMode
            updatePointerCapture()
        }
        var layoutDirty = false
        if (layout.coveredBottom != coveredBottomPx.toFloat()) {
            val growing = coveredBottomPx > layout.coveredBottom
            layout.coveredBottom = coveredBottomPx.toFloat()
            if (growing) layout.bringIntoSight(gesture.pointerX, gesture.pointerY, SIGHT_MARGIN_DP * density)
            layoutDirty = true
        }
        if (layout.coveredRight != coveredRightPx.toFloat()) {
            layout.coveredRight = coveredRightPx.toFloat()
            layoutDirty = true
        }
        if (layoutDirty) {
            layoutPicture()
            placeMouseButtons()
        }
        overlay.invalidate()
    }

    fun updateRemoteCursor(cursor: RemoteCursor) {
        remoteCursor = cursor
        overlay.invalidate()
    }

    private fun pressOnScreenButton(button: Int, down: Boolean) {
        sink.mouseButton(button, down, gesture.pointerX, gesture.pointerY, gameMode)
    }

    private fun slideOnScreenButton(dx: Float, dy: Float, dtMs: Long) {
        gesture.nudgeRelativeOrPointer(dx, dy, dtMs)
    }

    /** Left and right in the middle below, the middle button and the wheel at the right, all where
     *  nothing lies over the picture. */
    private fun placeMouseButtons() {
        if (width <= 0 || height <= 0) return
        val openWidth = width - layout.coveredRight
        val openHeight = height - layout.coveredBottom
        val wide = width > height
        val size = BUTTON_DP * density
        val wheelWidth = WHEEL_WIDTH_DP * density
        val wheelHeight = WHEEL_HEIGHT_DP * density
        val gap = 12f * density
        val half = size / 2 + 11f * density
        val rowY = min(height * (if (wide) 0.73f else 0.72f), openHeight - size / 2 - 14f * density)
        val sideY = if (wide) {
            min(height * 0.5f, openHeight / 2)
        } else {
            min(rowY, openHeight - wheelHeight / 2 - 14f * density)
        }
        val wheelX = openWidth - wheelWidth / 2 - gap
        val middleX = wheelX - wheelWidth / 2 - gap - size / 2
        // Upright there is no room beside the picture's middle: all in one row.
        val pairX = if (wide) width / 2f else min(width * 0.3f, middleX - size * 2 - 11f * density)
        fun put(v: View, x: Float, y: Float) {
            v.x = x - v.layoutParams.width / 2f
            v.y = y - v.layoutParams.height / 2f
        }
        put(mouseButtons[0], pairX - half, rowY)
        put(mouseButtons[1], pairX + half, rowY)
        put(mouseButtons[2], middleX, sideY)
        put(mouseWheel, wheelX, sideY)
    }

    // ---- Zoom, and the pixels asked for with it ----

    /** 完整显示 */
    fun showWhole() = animateZoom { layout.showWhole() }

    /** 铺满屏幕: no black bars, with the pointer (or the middle) in view. */
    fun fillScreen() = animateZoom {
        val pointer = !gameMode && !viewOnly
        layout.zoomAt(
            layout.fillZoom(),
            if (pointer) gesture.pointerX else 0.5f,
            if (pointer) gesture.pointerY else 0.5f,
        )
    }

    private fun animateZoom(change: () -> Unit) {
        zoomAnimator?.cancel()
        val from = floatArrayOf(layout.zoom, layout.panX, layout.panY)
        change()
        val to = floatArrayOf(layout.zoom, layout.panX, layout.panY)
        zoomAnimator = ValueAnimator.ofFloat(0f, 1f).apply {
            duration = 200
            addUpdateListener {
                val t = it.animatedValue as Float
                layout.zoom = from[0] + (to[0] - from[0]) * t
                layout.panX = from[1] + (to[1] - from[1]) * t
                layout.panY = from[2] + (to[2] - from[2]) * t
                layoutPicture()
            }
            addListener(object : AnimatorListenerAdapter() {
                override fun onAnimationEnd(animation: Animator) = zoomSettled()
            })
            start()
        }
    }

    private fun requestPicture() {
        removeCallbacks(requestPictureRunnable)
        requested = Triple(width, height, layout.zoom)
        engine.showPictureAt(width, height, layout.zoom)
    }

    /** The view and the zoom are what they will be for now. */
    private fun zoomSettled() {
        removeCallbacks(requestPictureRunnable)
        val (w, h, zoom) = requested
        val sameView = w == width && h == height
        if (sameView && layout.zoom == zoom) return
        val coarser = sameView && layout.zoom < zoom
        postDelayed(requestPictureRunnable, if (coarser) PictureRequest.COARSER_AFTER_MS else PictureRequest.SHARPER_AFTER_MS)
    }

    fun showSoftKeyboard(show: Boolean) {
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager ?: return
        softKeyboard = show
        if (show) {
            requestFocus()
            imm.restartInput(this)
            imm.showSoftInput(this, 0)
        } else {
            imm.hideSoftInputFromWindow(windowToken, 0)
            imm.restartInput(this)
        }
    }

    private fun applyFrameRateHint(target: Surface?) {
        if (Build.VERSION.SDK_INT < 30 || target == null || !target.isValid) return
        runCatching {
            target.setFrameRate(frameRate.toFloat(), Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
        }
    }

    private fun layoutPicture() {
        if (width <= 0 || height <= 0) return
        layout.clampPan()
        renderer?.place(layout.placement())
        overlay.invalidate()
        val zoom = layout.zoom
        if (zoom != publishedZoom) {
            publishedZoom = zoom
            // (Not in the middle of a layout pass.)
            post { onZoomChanged(zoom) }
        }
    }

    /** The picture follows the pointer; a finger that is the pointer already sees where it is. */
    private fun followPointer() {
        if (gameMode || (gesture.mode == TouchMode.Direct && !mouseInUse)) return
        if (layout.bringIntoSight(gesture.pointerX, gesture.pointerY, SIGHT_MARGIN_DP * density)) layoutPicture()
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        post { if (!hasFocus()) requestFocus() }
        if (Build.VERSION.SDK_INT >= 30) {
            requestUnbufferedDispatch(InputDevice.SOURCE_CLASS_POINTER or InputDevice.SOURCE_CLASS_TRACKBALL)
        }
    }

    override fun onDetachedFromWindow() {
        removeCallbacks(longPressRunnable)
        removeCallbacks(requestPictureRunnable)
        zoomAnimator?.cancel()
        releaseHeldInputs()
        renderer?.stop()
        renderer = null
        boundDecoder = null
        super.onDetachedFromWindow()
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        zoomAnimator?.cancel()
        layout.resize(w, h)
        layoutPicture()
        placeMouseButtons()
        if (oldw == 0 || oldh == 0) {
            // Asked for when connecting, for the phone held sideways; it may still be turning.
            postDelayed(requestPictureRunnable, PictureRequest.COARSER_AFTER_MS)
        } else {
            // Turned, or a window being dragged to another size: ask once, for the last of them.
            zoomSettled()
        }
    }

    override fun onWindowFocusChanged(hasWindowFocus: Boolean) {
        super.onWindowFocusChanged(hasWindowFocus)
        if (hasWindowFocus) {
            updatePointerCapture()
        } else {
            releaseHeldInputs()
        }
    }

    private fun releaseHeldInputs() {
        for (code in heldKeys.toList()) engine.sendKey(code, false)
        heldKeys.clear()
        winForMeta = false
        metaDown = false
        if (mouseButtonsDown != 0) {
            for ((bit, btn) in BUTTON_MAP) {
                if (mouseButtonsDown and bit != 0) {
                    sink.mouseButton(btn, false, gesture.pointerX, gesture.pointerY, gameMode)
                }
            }
            mouseButtonsDown = 0
        }
        engine.releaseAllInput()
    }

    // ---- Touch & external mouse handling ----

    /** A real mouse is this view's; fingers go to the picture (the overlay) or an on-screen button. */
    override fun onInterceptTouchEvent(event: MotionEvent): Boolean = fromMouse(event)

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (handsOff(event)) return true
        if (fromMouse(event)) return handleMouseTouch(event)
        return true
    }

    /** Whether touches do nothing here now ([inputOn]). */
    private fun handsOff(event: MotionEvent): Boolean {
        if (!inputOn && event.actionMasked == MotionEvent.ACTION_DOWN) onHandsOff()
        return !inputOn
    }

    private fun handleFingers(event: MotionEvent) {
        if (handsOff(event)) return
        fun x(finger: Int) = event.getX(event.findPointerIndex(fingers[finger]))
        fun y(finger: Int) = event.getY(event.findPointerIndex(fingers[finger]))
        val now = event.eventTime
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                if (event.actionMasked == MotionEvent.ACTION_DOWN) {
                    fingers.clear()
                    twoFingers = false
                }
                val i = event.actionIndex
                // One on what lies over the picture (the rail, the panel) is not on the picture.
                if (event.getX(i) > width - layout.coveredRight || event.getY(i) > height - layout.coveredBottom) return
                fingers.add(event.getPointerId(i))
                zoomAnimator?.cancel()
                if (fingers.size == 1) {
                    requestFocus()
                    gesture.onDown(x(0), y(0), now)
                    postDelayed(longPressRunnable, TouchGestureStateMachine.LONG_PRESS_MS)
                } else {
                    removeCallbacks(longPressRunnable)
                    removeCallbacks(requestPictureRunnable)
                    twoFingers = true
                    gesture.onPointerDown(fingers.size, x(0), y(0), x(1), y(1), now)
                }
            }
            MotionEvent.ACTION_MOVE -> when {
                fingers.size >= 2 -> gesture.onTwoFingerMove(x(0), y(0), x(1), y(1), now)
                // A finger that moved past the slop before the long press fired keeps moving
                // the pointer: onLongPress ignores it.
                fingers.size == 1 -> gesture.onSingleMove(x(0), y(0), now)
            }
            MotionEvent.ACTION_POINTER_UP -> {
                val id = event.getPointerId(event.actionIndex)
                if (id !in fingers) return
                if (fingers.size == 1) {
                    fingersGone(x(0), y(0), now, cancelled = false)
                } else {
                    fingers.remove(id)
                    gesture.onPointerUp(fingers.size, x(0), y(0), now)
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> if (fingers.isNotEmpty()) {
                fingersGone(x(0), y(0), now, event.actionMasked == MotionEvent.ACTION_CANCEL)
            }
        }
    }

    private fun fingersGone(x: Float, y: Float, now: Long, cancelled: Boolean) {
        removeCallbacks(longPressRunnable)
        fingers.clear()
        gesture.onUp(x, y, now, cancelled)
        if (twoFingers) zoomSettled()
        twoFingers = false
    }

    private fun fromMouse(event: MotionEvent): Boolean =
        event.isFromSource(InputDevice.SOURCE_MOUSE) || event.getToolType(0) == MotionEvent.TOOL_TYPE_MOUSE

    private fun handleMouseTouch(event: MotionEvent): Boolean {
        requestFocus()
        if (event.actionMasked == MotionEvent.ACTION_DOWN) pressHere = true
        mouseAt(event.x, event.y)
        updateMouseButtons(event.buttonState)
        if (event.actionMasked == MotionEvent.ACTION_UP || event.actionMasked == MotionEvent.ACTION_CANCEL) {
            pressHere = false
        }
        return true
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        if (!event.isFromSource(InputDevice.SOURCE_CLASS_POINTER)) return super.onGenericMotionEvent(event)
        if (!inputOn) {
            if (event.actionMasked == MotionEvent.ACTION_SCROLL) onHandsOff()
            return super.onGenericMotionEvent(event)
        }
        val mouse = fromMouse(event)
        when (event.actionMasked) {
            MotionEvent.ACTION_HOVER_MOVE, MotionEvent.ACTION_HOVER_ENTER -> {
                if (!mouse) return super.onGenericMotionEvent(event)
                mouseAt(event.x, event.y)
                updateMouseButtons(if (pressHere) event.buttonState else event.buttonState and mouseButtonsDown)
            }
            MotionEvent.ACTION_SCROLL -> {
                scrollRestV += event.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120f
                scrollRestH += event.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120f
                val v = scrollRestV.roundToInt()
                val h = scrollRestH.roundToInt()
                if (v != 0 || h != 0) {
                    scrollRestV -= v
                    scrollRestH -= h
                    engine.sendScroll(h, v, preciseScroll(event))
                }
            }
            MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE -> {
                if (!mouse) return super.onGenericMotionEvent(event)
                if (pressHere) mouseAt(event.x, event.y)
                if (event.buttonState and MotionEvent.BUTTON_SECONDARY != 0) {
                    secondaryAt = SystemClock.uptimeMillis()
                }
                updateMouseButtons(if (pressHere) event.buttonState else event.buttonState and mouseButtonsDown)
            }
            else -> return super.onGenericMotionEvent(event)
        }
        return true
    }

    override fun onCapturedPointerEvent(event: MotionEvent): Boolean {
        when (event.actionMasked) {
            MotionEvent.ACTION_MOVE, MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP -> {
                if (event.x != 0f || event.y != 0f) {
                    if (gameMode) {
                        engine.sendMouseRelative(
                            (event.x * gesture.sensitivity).roundToInt(),
                            (event.y * gesture.sensitivity).roundToInt(),
                        )
                    } else {
                        val s = layout.shown()
                        if (s.width > 0f && s.height > 0f) {
                            gesture.pointerX = (gesture.pointerX + event.x / s.width).coerceIn(0f, 1f)
                            gesture.pointerY = (gesture.pointerY + event.y / s.height).coerceIn(0f, 1f)
                            sink.movePointer(gesture.pointerX, gesture.pointerY)
                        }
                    }
                }
            }
            MotionEvent.ACTION_SCROLL -> {
                val v = (event.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120f).roundToInt()
                val h = (event.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120f).roundToInt()
                if (v != 0 || h != 0) engine.sendScroll(h, v, preciseScroll(event))
            }
        }
        updateMouseButtons(event.buttonState)
        return true
    }

    /** A mouse wheel moves whole notches; a touchpad scrolls in fractions of one. */
    private fun preciseScroll(event: MotionEvent): Boolean =
        event.getAxisValue(MotionEvent.AXIS_VSCROLL) % 1f != 0f || event.getAxisValue(MotionEvent.AXIS_HSCROLL) % 1f != 0f

    private fun mouseAt(x: Float, y: Float) {
        if (!mouseInUse) {
            mouseInUse = true
            updatePointerCapture()
        }
        val (rx, ry) = layout.toRemote(x, y)
        gesture.pointerX = rx
        gesture.pointerY = ry
        if (!gameMode) sink.movePointer(rx, ry)
        overlay.invalidate()
    }

    private fun updateMouseButtons(state: Int) {
        val wanted = state and MOUSE_BUTTON_MASK
        val changed = wanted xor mouseButtonsDown
        if (changed == 0) return
        for ((bit, btn) in BUTTON_MAP) {
            if (changed and bit == 0) continue
            val down = wanted and bit != 0
            if (down && bit == MotionEvent.BUTTON_SECONDARY) secondaryAt = SystemClock.uptimeMillis()
            sink.mouseButton(btn, down, gesture.pointerX, gesture.pointerY, gameMode)
        }
        mouseButtonsDown = wanted
    }

    override fun onResolvePointerIcon(event: MotionEvent, pointerIndex: Int): PointerIcon =
        PointerIcon.getSystemIcon(context, if (inputOn) PointerIcon.TYPE_NULL else PointerIcon.TYPE_ARROW)

    private fun updatePointerCapture() {
        val want = mouseInUse && gameMode
        if (want && hasWindowFocus() && !hasPointerCapture()) {
            requestPointerCapture()
        } else if (!want && hasPointerCapture()) {
            releasePointerCapture()
        }
    }

    // ---- Soft keyboard IME & Physical keyboard ----

    override fun onCheckIsTextEditor(): Boolean = softKeyboard

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? {
        if (!softKeyboard) return null
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN or EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_ACTION_NONE
        outAttrs.initialSelStart = 0
        outAttrs.initialSelEnd = 0
        return object : BaseInputConnection(this, true) {
            private fun clear() {
                val text = editable ?: return
                removeComposingSpans(text)
                text.clear()
            }

            override fun commitText(text: CharSequence, newCursorPosition: Int): Boolean {
                clear()
                sendCommittedText(text.toString())
                return true
            }

            override fun finishComposingText(): Boolean {
                val text = editable
                val composed = if (text != null) {
                    val start = getComposingSpanStart(text)
                    val end = getComposingSpanEnd(text)
                    if (start in 0 until end) text.subSequence(start, end).toString() else ""
                } else {
                    ""
                }
                clear()
                if (composed.isNotEmpty()) sendCommittedText(composed)
                return true
            }

            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                val text = editable
                if (text != null && text.isNotEmpty()) return super.deleteSurroundingText(beforeLength, afterLength)
                repeat(max(1, beforeLength)) {
                    engine.sendKey(Keys.BACKSPACE, true)
                    engine.sendKey(Keys.BACKSPACE, false)
                }
                repeat(afterLength) {
                    engine.sendKey(Keys.DELETE, true)
                    engine.sendKey(Keys.DELETE, false)
                }
                onTyped()
                return true
            }

            override fun sendKeyEvent(event: KeyEvent): Boolean {
                handleSoftKey(event)
                return true
            }

            override fun performEditorAction(actionCode: Int): Boolean {
                engine.sendKey(Keys.ENTER, true)
                engine.sendKey(Keys.ENTER, false)
                onTyped()
                return true
            }
        }
    }

    private fun sendCommittedText(text: String) {
        // Keys go with the modifiers held for them; what is pasted instead must not.
        val typed = text.all { it == '\n' || Keys.forChar(it) != null }
        if (!typed) onTyped()
        val lines = text.split('\n')
        lines.forEachIndexed { i, line ->
            if (line.isNotEmpty()) engine.sendText(line)
            if (i < lines.size - 1) {
                engine.sendKey(Keys.ENTER, true)
                engine.sendKey(Keys.ENTER, false)
            }
        }
        if (typed) onTyped()
    }

    override fun dispatchKeyEventPreIme(event: KeyEvent): Boolean =
        handlePhysicalKey(event) || super.dispatchKeyEventPreIme(event)

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean =
        handlePhysicalKey(event) || handleSoftKey(event) || super.onKeyDown(keyCode, event)

    override fun onKeyUp(keyCode: Int, event: KeyEvent): Boolean =
        handlePhysicalKey(event) || handleSoftKey(event) || super.onKeyUp(keyCode, event)

    private fun handlePhysicalKey(event: KeyEvent): Boolean {
        val code = event.keyCode
        if (!inputOn) {
            val keyboard = event.device?.let { !it.isVirtual && it.keyboardType == InputDevice.KEYBOARD_TYPE_ALPHABETIC } == true
            if (!keyboard || event.isFromSource(InputDevice.SOURCE_MOUSE) || Keys.forPhysicalKeyCode(code) == null) return false
            if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0 && !KeyEvent.isModifierKey(code)) onHandsOff()
            return true
        }
        if ((code == KeyEvent.KEYCODE_BACK || code == KeyEvent.KEYCODE_FORWARD) &&
            event.isFromSource(InputDevice.SOURCE_MOUSE)
        ) {
            val bit = if (code == KeyEvent.KEYCODE_BACK) MotionEvent.BUTTON_BACK else MotionEvent.BUTTON_FORWARD
            val down = event.action == KeyEvent.ACTION_DOWN
            if (code == KeyEvent.KEYCODE_BACK && down &&
                (mouseButtonsDown and MotionEvent.BUTTON_SECONDARY != 0 ||
                    SystemClock.uptimeMillis() - secondaryAt < RIGHT_AS_BACK_MS)
            ) {
                return true
            }
            if (down && event.repeatCount == 0) updateMouseButtons(mouseButtonsDown or bit)
            else if (!down) updateMouseButtons(mouseButtonsDown and bit.inv())
            return true
        }
        val device = event.device ?: return false
        if (device.isVirtual || !event.isFromSource(InputDevice.SOURCE_KEYBOARD) ||
            device.keyboardType != InputDevice.KEYBOARD_TYPE_ALPHABETIC
        ) {
            return false
        }
        if (event.action == KeyEvent.ACTION_MULTIPLE) return false
        val rawScancode = Keys.forPhysicalKeyCode(code) ?: return false
        val scancode = mapPhysicalScancode(rawScancode)
        val down = event.action == KeyEvent.ACTION_DOWN
        if (softKeyboard && down) {
            showSoftKeyboard(false)
            onKeyboardHiddenByHardware()
        }

        val isMeta = code == KeyEvent.KEYCODE_META_LEFT || code == KeyEvent.KEYCODE_META_RIGHT
        if (isMeta) {
            metaDown = down
        } else if (!metaDown) {
            val metaHeld = event.metaState and KeyEvent.META_META_ON != 0
            val mappedMeta = mapPhysicalScancode(Keys.WIN)
            if (metaHeld && down && !winForMeta) {
                sendTrackKey(mappedMeta, true)
                winForMeta = true
            } else if (!metaHeld && winForMeta) {
                sendTrackKey(mappedMeta, false)
                winForMeta = false
            }
        }
        sendTrackKey(scancode, down)
        if (!down && winForMeta && !KeyEvent.isModifierKey(code)) {
            sendTrackKey(mapPhysicalScancode(Keys.WIN), false)
            winForMeta = false
        }
        return true
    }

    private fun mapPhysicalScancode(scancode: Int): Int {
        if (!hostIsMac || !swapCtrlCmd) return scancode
        return when (scancode) {
            Keys.CTRL -> Keys.WIN
            Keys.CTRL_RIGHT -> Keys.WIN_RIGHT
            Keys.WIN -> Keys.CTRL
            Keys.WIN_RIGHT -> Keys.CTRL_RIGHT
            else -> scancode
        }
    }

    private fun sendTrackKey(scancode: Int, down: Boolean) {
        if (down) heldKeys.add(scancode) else heldKeys.remove(scancode)
        engine.sendKey(scancode, down)
    }

    private fun handleSoftKey(event: KeyEvent): Boolean {
        if (!inputOn) return false
        val code = Keys.forPhysicalKeyCode(event.keyCode)
        val down = event.action == KeyEvent.ACTION_DOWN
        if (code != null && !KeyEvent.isModifierKey(event.keyCode) && event.keyCode !in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z &&
            event.keyCode !in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9
        ) {
            engine.sendKey(code, down)
            if (!down) onTyped()
            return true
        }
        if (down && event.unicodeChar != 0) {
            sendCommittedText(String(Character.toChars(event.unicodeChar)))
            return true
        }
        return !down && event.unicodeChar != 0
    }

    private inner class CursorOverlay(context: Context) : View(context) {
        private val fill = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Color.WHITE }
        private val edge = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = Color.BLACK
            style = Paint.Style.STROKE
            strokeWidth = 1.0f * density
        }
        private val bitmapPaint = Paint(Paint.FILTER_BITMAP_FLAG)
        private val arrow = Path()
        private val src = Rect()
        private val dst = RectF()

        init {
            setWillNotDraw(false)
        }

        @SuppressLint("ClickableViewAccessibility")
        override fun onTouchEvent(event: MotionEvent): Boolean {
            handleFingers(event)
            return true
        }

        override fun onDraw(canvas: Canvas) {
            if (cursorInVideo || gameMode || viewOnly) return
            if (gesture.mode != TouchMode.Trackpad && !mouseInUse) return
            val s = layout.shown()
            if (s.width <= 0f || s.height <= 0f) return
            val px = s.left + gesture.pointerX * s.width
            val py = s.top + gesture.pointerY * s.height
            val bmp = remoteCursor.bitmap
            if (bmp != null && !bmp.isRecycled) {
                val maxSide = max(bmp.width, bmp.height).coerceAtLeast(1).toFloat()
                val naturalScale = if (layout.pictureWidth > 0) {
                    s.width / layout.pictureWidth.toFloat()
                } else {
                    0.32f * density
                }
                val scale = naturalScale.coerceIn((14f * density) / maxSide, (22f * density) / maxSide)
                src.set(0, 0, bmp.width, bmp.height)
                dst.set(
                    px - remoteCursor.hotX * scale,
                    py - remoteCursor.hotY * scale,
                    px + (bmp.width - remoteCursor.hotX) * scale,
                    py + (bmp.height - remoteCursor.hotY) * scale,
                )
                canvas.drawBitmap(bmp, src, dst, bitmapPaint)
                return
            }
            arrow.reset()
            arrow.moveTo(px, py)
            arrow.lineTo(px, py + 14f * density)
            arrow.lineTo(px + 3.5f * density, py + 11f * density)
            arrow.lineTo(px + 6.2f * density, py + 16.5f * density)
            arrow.lineTo(px + 8.2f * density, py + 15.6f * density)
            arrow.lineTo(px + 5.6f * density, py + 10.2f * density)
            arrow.lineTo(px + 10.2f * density, py + 10.2f * density)
            arrow.close()
            canvas.drawPath(arrow, fill)
            canvas.drawPath(arrow, edge)
        }
    }

    companion object {
        private const val RIGHT_AS_BACK_MS = 300L

        /** Room kept around the pointer when the picture moves with it. */
        private const val SIGHT_MARGIN_DP = 48f

        private const val BUTTON_DP = 52f
        private const val WHEEL_WIDTH_DP = 30f
        private const val WHEEL_HEIGHT_DP = 114f

        private val BUTTON_MAP = listOf(
            MotionEvent.BUTTON_PRIMARY to UulanNative.BUTTON_LEFT,
            MotionEvent.BUTTON_SECONDARY to UulanNative.BUTTON_RIGHT,
            MotionEvent.BUTTON_TERTIARY to UulanNative.BUTTON_MIDDLE,
            MotionEvent.BUTTON_BACK to UulanNative.BUTTON_X1,
            MotionEvent.BUTTON_FORWARD to UulanNative.BUTTON_X2,
        )
        private val MOUSE_BUTTON_MASK = BUTTON_MAP.fold(0) { acc, (bit, _) -> acc or bit }
    }
}
