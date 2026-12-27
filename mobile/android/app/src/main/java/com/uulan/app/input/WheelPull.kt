package com.uulan.app.input

import kotlin.math.abs

/** How a wheel held away from its middle scrolls: the further, the faster. */
class WheelPull {
    /** -1 (all the way up) .. 1. */
    var pull = 0f
    private var rest = 0f

    fun start() {
        pull = 0f
        rest = 0f
    }

    /** What to scroll for the last [seconds], in 1/120 notches (up is positive). */
    fun tick(seconds: Float): Int {
        val t = abs(pull)
        if (t <= DEAD) return 0
        val notchesPerSecond = 2f + 26f * t * t
        rest += (if (pull < 0f) 1f else -1f) * notchesPerSecond * 120f * seconds
        val units = rest.toInt()
        rest -= units
        return units
    }

    private companion object {
        const val DEAD = 0.12f
    }
}
