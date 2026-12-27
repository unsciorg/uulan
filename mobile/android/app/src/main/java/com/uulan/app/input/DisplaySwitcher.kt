package com.uulan.app.input

import com.uulan.app.core.UulanNative
import kotlin.math.abs

/**
 * Pure helpers for multi-display swipe switching and quick action key combos
 * used by the landscape right quick rail.
 */
object DisplaySwitcher {
    fun nextDisplayIndex(
        currentIndex: Int,
        displayCount: Int,
        swipeDeltaY: Float,
        thresholdPx: Float,
    ): Int? {
        if (displayCount <= 1 || abs(swipeDeltaY) < thresholdPx) return null
        val safeCurrent = currentIndex.coerceIn(0, displayCount - 1)
        return if (swipeDeltaY < 0f) {
            (safeCurrent + 1) % displayCount
        } else {
            (safeCurrent - 1 + displayCount) % displayCount
        }
    }

    fun showDesktopCombo(hostOs: Int): List<Int> =
        if (hostOs == UulanNative.OS_WINDOWS) {
            listOf(Keys.WIN, 0x20) // Win+D
        } else {
            listOf(Keys.F[10]) // F11 (⌘F3 is another key on a Mac keyboard than F3: injected it does nothing)
        }

    fun allWindowsCombo(hostOs: Int): List<Int> =
        if (hostOs == UulanNative.OS_WINDOWS) {
            listOf(Keys.WIN, Keys.TAB) // Win+Tab
        } else {
            listOf(Keys.CTRL, Keys.UP) // Ctrl+Up (Mission Control)
        }

    fun formatDuration(totalSeconds: Long): String {
        val sec = totalSeconds.coerceAtLeast(0L)
        val h = sec / 3600L
        val m = (sec % 3600L) / 60L
        val s = sec % 60L
        return String.format("%02d:%02d:%02d", h, m, s)
    }
}
