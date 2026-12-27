package com.uulan.app

import com.uulan.app.core.UulanNative
import com.uulan.app.input.PictureLayout
import com.uulan.app.input.TouchGestureStateMachine
import com.uulan.app.model.TouchMode
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class TouchGestureStateMachineTest {
    private sealed class Event {
        data class Move(val x: Float, val y: Float) : Event()
        data class Rel(val dx: Int, val dy: Int) : Event()
        data class Btn(val button: Int, val down: Boolean, val x: Float, val y: Float, val here: Boolean) : Event()
        data class Scroll(val dx: Int, val dy: Int) : Event()
        data object Layout : Event()
        data object Haptic : Event()
    }

    private fun createMachine(
        mode: TouchMode = TouchMode.Trackpad,
        naturalScroll: Boolean = true,
    ): Pair<TouchGestureStateMachine, MutableList<Event>> {
        val events = ArrayList<Event>()
        val layout = PictureLayout().apply {
            viewWidth = 1000
            viewHeight = 1000
            pictureWidth = 1000
            pictureHeight = 1000
        }
        val sm = TouchGestureStateMachine(
            layout = layout,
            density = 2f,
            touchSlop = 8f,
            sink = object : TouchGestureStateMachine.InputSink {
                override fun movePointer(xNorm: Float, yNorm: Float) {
                    events += Event.Move(xNorm, yNorm)
                }

                override fun moveRelative(dx: Int, dy: Int) {
                    events += Event.Rel(dx, dy)
                }

                override fun mouseButton(button: Int, down: Boolean, xNorm: Float, yNorm: Float, here: Boolean) {
                    events += Event.Btn(button, down, xNorm, yNorm, here)
                }

                override fun scroll(dx: Int, dy: Int) {
                    events += Event.Scroll(dx, dy)
                }

                override fun onLayoutChanged() {
                    events += Event.Layout
                }

                override fun onHaptic() {
                    events += Event.Haptic
                }
            },
        ).apply {
            this.mode = mode
            this.naturalScroll = naturalScroll
        }
        return sm to events
    }

    @Test
    fun onlyWatchingPansAndZoomsButNeverClicks() {
        for (mode in TouchMode.entries) {
            val (sm, events) = createMachine(mode)
            sm.viewOnly = true
            // Tap, long press, drag, two-finger tap.
            sm.onDown(200f, 200f, 0L)
            sm.onUp(200f, 200f, 50L, false)
            sm.onDown(200f, 200f, 100L)
            sm.onLongPress()
            sm.onSingleMove(300f, 300f, 700L)
            sm.onUp(300f, 300f, 720L, false)
            sm.onDown(200f, 200f, 2000L)
            sm.onPointerDown(2, 200f, 200f, 400f, 200f, 2010L)
            sm.onPointerUp(1, 200f, 200f, 2050L)
            sm.onUp(200f, 200f, 2060L, false)
            assertEquals(mode.name, emptyList<Event>(), events)

            sm.onDown(400f, 500f, 3000L)
            sm.onPointerDown(2, 400f, 500f, 600f, 500f, 3010L)
            for (d in 1..8) sm.onTwoFingerMove(400f - 20 * d, 500f, 600f + 20 * d, 500f, 3010L + 16 * d)
            sm.onPointerUp(1, 240f, 500f, 3200L)
            sm.onSingleMove(200f, 480f, 3216L)
            sm.onUp(200f, 480f, 3230L, false)
            assertTrue(mode.name, events.isNotEmpty())
            assertTrue(mode.name, events.all { it is Event.Layout })
        }
    }

    @Test
    fun trackpadTapDoubleTapDragAndMultiFingerClicks() {
        val (sm, events) = createMachine(TouchMode.Trackpad)

        // Single tap -> left click
        sm.onDown(200f, 200f, 100L)
        sm.onUp(200f, 200f, 160L, false)
        assertEquals(2, events.size)
        assertTrue(events[0] is Event.Btn && (events[0] as Event.Btn).let { it.button == UulanNative.BUTTON_LEFT && it.down })
        assertTrue(events[1] is Event.Btn && (events[1] as Event.Btn).let { it.button == UulanNative.BUTTON_LEFT && !it.down })

        events.clear()
        // Double tap and hold -> drag with left button held
        sm.onDown(200f, 200f, 250L)
        assertTrue(events.any { it is Event.Btn && it.button == UulanNative.BUTTON_LEFT && it.down })
        sm.onSingleMove(260f, 200f, 280L)
        assertTrue(events.any { it is Event.Move })
        sm.onUp(260f, 200f, 320L, false)
        assertTrue(events.last() is Event.Btn && (events.last() as Event.Btn).let { it.button == UulanNative.BUTTON_LEFT && !it.down })

        events.clear()
        // Two-finger tap -> right click
        sm.onDown(200f, 200f, 1000L)
        sm.onPointerDown(2, 200f, 200f, 300f, 200f, 1010L)
        sm.onPointerUp(1, 200f, 200f, 1060L)
        sm.onUp(200f, 200f, 1070L, false)
        assertTrue(events.any { it is Event.Btn && it.button == UulanNative.BUTTON_RIGHT && it.down })
        assertTrue(events.any { it is Event.Btn && it.button == UulanNative.BUTTON_RIGHT && !it.down })

        events.clear()
        // Three-finger tap -> middle click
        sm.onDown(200f, 200f, 2000L)
        sm.onPointerDown(2, 200f, 200f, 300f, 200f, 2005L)
        sm.onPointerDown(3, 200f, 200f, 300f, 200f, 2010L)
        sm.onPointerUp(2, 200f, 200f, 2050L)
        sm.onPointerUp(1, 200f, 200f, 2060L)
        sm.onUp(200f, 200f, 2070L, false)
        assertTrue(events.any { it is Event.Btn && it.button == UulanNative.BUTTON_MIDDLE && it.down })
    }

    @Test
    fun trackpadLongPressDragsWithoutDoubleTap() {
        val (sm, events) = createMachine(TouchMode.Trackpad)

        // Hold still: the long press presses the left button where the pointer is.
        sm.onDown(200f, 200f, 5000L)
        sm.onSingleMove(201f, 200f, 5200L)
        assertTrue(events.none { it is Event.Btn })
        sm.onLongPress()
        assertTrue(events.single { it is Event.Btn }.let { (it as Event.Btn).button == UulanNative.BUTTON_LEFT && it.down })
        // Moving drags, lifting releases (no extra click).
        sm.onSingleMove(300f, 260f, 5600L)
        assertTrue(events.any { it is Event.Move })
        sm.onUp(300f, 260f, 5700L, false)
        val buttons = events.filterIsInstance<Event.Btn>()
        assertEquals(2, buttons.size)
        assertTrue(buttons.last().let { it.button == UulanNative.BUTTON_LEFT && !it.down })

        events.clear()
        // Moving first is a pointer move: a late long press does nothing.
        sm.onDown(200f, 200f, 7000L)
        sm.onSingleMove(260f, 200f, 7100L)
        sm.onLongPress()
        sm.onUp(260f, 200f, 7600L, false)
        assertTrue(events.none { it is Event.Btn })
    }

    @Test
    fun twoFingerPinchZoomsAndScrollRespectsDirection() {
        val (sm, events) = createMachine(TouchMode.Trackpad, naturalScroll = true)
        sm.onDown(400f, 500f, 100L)
        sm.onPointerDown(2, 400f, 500f, 600f, 500f, 110L)
        // Spread fingers vertically neutral? Keep same spread (200px) and move down by 120px -> scroll
        sm.onTwoFingerMove(400f, 620f, 600f, 620f, 160L)
        val scrollNatural = events.filterIsInstance<Event.Scroll>().first()
        assertTrue(scrollNatural.dy > 0)
        sm.onUp(400f, 620f, 180L, false)

        // Reverse scroll direction
        val (smRev, eventsRev) = createMachine(TouchMode.Trackpad, naturalScroll = false)
        smRev.onDown(400f, 500f, 100L)
        smRev.onPointerDown(2, 400f, 500f, 600f, 500f, 110L)
        smRev.onTwoFingerMove(400f, 620f, 600f, 620f, 160L)
        val scrollRev = eventsRev.filterIsInstance<Event.Scroll>().first()
        assertTrue(scrollRev.dy < 0)
        smRev.onUp(400f, 620f, 180L, false)

        // Pinch zoom: spread significantly (>24dp and >16% ratio) -> zooms
        events.clear()
        sm.onDown(400f, 500f, 500L)
        sm.onPointerDown(2, 400f, 500f, 600f, 500f, 510L)
        sm.onTwoFingerMove(250f, 500f, 750f, 500f, 560L)
        assertTrue(events.any { it is Event.Layout })
    }

    @Test
    fun twoFingerVerticalScrollWithSlightSpreadJitterDoesNotPinchZoom() {
        val (sm, events) = createMachine(TouchMode.Trackpad, naturalScroll = true)
        sm.onDown(400f, 300f, 100L)
        sm.onPointerDown(2, 400f, 300f, 600f, 300f, 110L)
        // Move down by 140px while finger spread drifts by ~12% (200px -> 224px)
        sm.onTwoFingerMove(388f, 440f, 612f, 440f, 160L)
        // Further spread drift after locking into scroll still stays in scroll mode
        sm.onTwoFingerMove(360f, 620f, 640f, 620f, 210L)
        assertTrue(events.any { it is Event.Scroll && it.dy > 0 })
        assertTrue(events.none { it is Event.Layout })
        sm.onUp(360f, 620f, 240L, false)
    }

    @Test
    fun directModeMovesAndLongPressRightClicks() {
        val (sm, events) = createMachine(TouchMode.Direct)
        sm.onDown(250f, 750f, 100L)
        assertTrue(events.first() == Event.Move(0.25f, 0.75f))
        sm.onLongPress()
        assertTrue(events.any { it is Event.Haptic })
        assertTrue(events.any { it is Event.Btn && it.button == UulanNative.BUTTON_RIGHT && it.down })
        sm.onUp(250f, 750f, 700L, false)
    }
}
