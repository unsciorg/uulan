package com.uulan.app

import com.uulan.app.input.Keys
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class KeysTest {
    @Test
    fun extendedScancodesFollowProtocolE0Encoding() {
        assertEquals(0xE04B, Keys.LEFT)
        assertEquals(0xE04D, Keys.RIGHT)
        assertEquals(0xE048, Keys.UP)
        assertEquals(0xE050, Keys.DOWN)
        assertEquals(0xE05B, Keys.WIN)
        assertTrue(Keys.isExtended(Keys.LEFT))
        assertTrue(Keys.isExtended(Keys.WIN))
        assertFalse(Keys.isExtended(Keys.CTRL))
    }

    // Key codes and characters -> scancodes: crates/core/src/keymap.rs (its tests run in Rust).
}
