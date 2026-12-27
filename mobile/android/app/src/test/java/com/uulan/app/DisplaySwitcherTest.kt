package com.uulan.app

import com.uulan.app.core.UulanNative
import com.uulan.app.input.DisplaySwitcher
import com.uulan.app.input.Keys
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class DisplaySwitcherTest {
    @Test
    fun singleDisplayAndShortSwipesAreIgnored() {
        assertNull(DisplaySwitcher.nextDisplayIndex(0, 1, -120f, 48f))
        assertNull(DisplaySwitcher.nextDisplayIndex(0, 0, 120f, 48f))
        assertNull(DisplaySwitcher.nextDisplayIndex(0, 2, -47.5f, 48f))
        assertNull(DisplaySwitcher.nextDisplayIndex(1, 2, 30f, 48f))
    }

    @Test
    fun verticalSwipesCycleAcrossMultipleDisplays() {
        // Swipe up -> next display (wrapping around)
        assertEquals(1, DisplaySwitcher.nextDisplayIndex(0, 3, -60f, 48f))
        assertEquals(2, DisplaySwitcher.nextDisplayIndex(1, 3, -60f, 48f))
        assertEquals(0, DisplaySwitcher.nextDisplayIndex(2, 3, -60f, 48f))

        // Swipe down -> previous display (wrapping around)
        assertEquals(2, DisplaySwitcher.nextDisplayIndex(0, 3, 60f, 48f))
        assertEquals(1, DisplaySwitcher.nextDisplayIndex(2, 3, 60f, 48f))
        assertEquals(0, DisplaySwitcher.nextDisplayIndex(1, 3, 60f, 48f))
    }

    @Test
    fun combosMatchWindowsAndMacHostsAndDurationFormats() {
        assertEquals(listOf(Keys.WIN, 0x20), DisplaySwitcher.showDesktopCombo(UulanNative.OS_WINDOWS))
        assertEquals(listOf(Keys.WIN, Keys.TAB), DisplaySwitcher.allWindowsCombo(UulanNative.OS_WINDOWS))
        assertEquals(listOf(0x57), DisplaySwitcher.showDesktopCombo(UulanNative.OS_MAC))
        assertEquals(listOf(Keys.CTRL, Keys.UP), DisplaySwitcher.allWindowsCombo(UulanNative.OS_MAC))
        assertEquals("00:00:12", DisplaySwitcher.formatDuration(12L))
        assertEquals("01:02:03", DisplaySwitcher.formatDuration(3723L))
    }
}
