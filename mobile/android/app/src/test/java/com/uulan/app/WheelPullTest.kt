package com.uulan.app

import com.uulan.app.input.WheelPull
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class WheelPullTest {
    @Test
    fun wheelScrollsFasterTheFurtherItIsPulled() {
        fun second(pull: Float): Int {
            val wheel = WheelPull()
            wheel.pull = pull
            return (1..60).sumOf { wheel.tick(1 / 60f) }
        }
        assertEquals(0, second(0.1f))
        assertTrue(second(-0.4f) > 0)
        assertTrue(second(-1f) > 2 * second(-0.4f))
        assertEquals(-second(-1f), second(1f))
    }
}
