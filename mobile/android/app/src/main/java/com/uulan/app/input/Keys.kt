package com.uulan.app.input

import com.uulan.app.core.UulanNative

/**
 * PC Set-1 scancodes matching `PROTOCOL.md` (`0xE0` high byte for extended keys, e.g. `0xE04B` = Left).
 * Which key or character is which scancode is mapped once in Rust (crates/core/src/keymap.rs).
 */
object Keys {
    const val ESC = 0x01
    const val BACKSPACE = 0x0E
    const val TAB = 0x0F
    const val ENTER = 0x1C
    const val CTRL = 0x1D
    const val SHIFT = 0x2A
    const val SHIFT_RIGHT = 0x36
    const val ALT = 0x38
    const val SPACE = 0x39
    const val CAPS_LOCK = 0x3A
    const val SCROLL_LOCK = 0x46
    const val NUM_LOCK = 0x45

    // Extended keys encoded with 0xE0 in the high byte.
    const val CTRL_RIGHT = 0xE01D
    const val ALT_RIGHT = 0xE038
    const val PRINT_SCREEN = 0xE037
    const val HOME = 0xE047
    const val UP = 0xE048
    const val PAGE_UP = 0xE049
    const val LEFT = 0xE04B
    const val RIGHT = 0xE04D
    const val END = 0xE04F
    const val DOWN = 0xE050
    const val PAGE_DOWN = 0xE051
    const val INSERT = 0xE052
    const val DELETE = 0xE053
    const val WIN = 0xE05B
    const val WIN_RIGHT = 0xE05C
    const val MENU = 0xE05D
    const val ENTER_NUMPAD = 0xE01C
    const val DIVIDE_NUMPAD = 0xE035

    val F = intArrayOf(0x3B, 0x3C, 0x3D, 0x3E, 0x3F, 0x40, 0x41, 0x42, 0x43, 0x44, 0x57, 0x58)

    fun isExtended(scancode: Int): Boolean = (scancode and 0xFF00) == 0xE000

    fun isModifier(scancode: Int): Boolean =
        scancode == CTRL || scancode == CTRL_RIGHT ||
            scancode == SHIFT || scancode == SHIFT_RIGHT ||
            scancode == ALT || scancode == ALT_RIGHT ||
            scancode == WIN || scancode == WIN_RIGHT

    /** Maps a printable ASCII character to `(scancode, needsShift)` on a US keyboard layout. */
    fun forChar(c: Char): Pair<Int, Boolean>? {
        val v = UulanNative.keyForChar(c.code)
        return if (v == 0) null else (v and 0xFFFF) to ((v and 0x10000) != 0)
    }

    /** Maps Android physical [android.view.KeyEvent] keyCode to PC Set-1 scancode (with `0xE0` high byte if extended). */
    fun forPhysicalKeyCode(keyCode: Int): Int? = UulanNative.keyFromAndroid(keyCode).takeIf { it != 0 }
}
