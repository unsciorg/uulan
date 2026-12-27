package com.uulan.app.model

import android.content.Context
import android.content.SharedPreferences

/**
 * Android-specific touch & mobile UX preferences stored in SharedPreferences.
 */
data class MobileControlPrefs(
    val touchMode: TouchMode = TouchMode.Trackpad,
    val sensitivity: Float = 1.0f,
    val naturalScroll: Boolean = true,
    val hapticFeedback: Boolean = true,
    val keepScreenOn: Boolean = true,
    /** The on-screen mouse buttons, in 鼠标指针 mode. */
    val showMouseButtons: Boolean = true,
    val toolbarHiding: ToolbarHiding = ToolbarHiding.Never,
    /** Computers ("addr:port") this phone was last a second screen of: offered first there. */
    val screenOf: Set<String> = emptySet(),
    /** How the phone was held as a second screen. */
    val screenPortrait: Boolean = false,
) {
    /** [endpoint] was connected to, as its second screen or (null) to control it. */
    fun used(endpoint: String, screen: SecondScreenState?): MobileControlPrefs =
        if (screen == null) copy(screenOf = screenOf - endpoint)
        else copy(screenOf = screenOf + endpoint, screenPortrait = screen.portrait)
}

class MobilePrefsStore(context: Context) {
    private val prefs: SharedPreferences =
        context.applicationContext.getSharedPreferences("uulan_mobile_prefs", Context.MODE_PRIVATE)

    fun load(): MobileControlPrefs = MobileControlPrefs(
        touchMode = TouchMode.fromId(prefs.getString(KEY_TOUCH_MODE, null)),
        sensitivity = prefs.getFloat(KEY_SENSITIVITY, 1.0f).coerceIn(0.25f, 3.0f),
        naturalScroll = prefs.getBoolean(KEY_NATURAL_SCROLL, true),
        hapticFeedback = prefs.getBoolean(KEY_HAPTIC, true),
        keepScreenOn = prefs.getBoolean(KEY_KEEP_SCREEN_ON, true),
        showMouseButtons = prefs.getBoolean(KEY_MOUSE_BUTTONS, true),
        toolbarHiding = ToolbarHiding.fromId(prefs.getString(KEY_TOOLBAR_HIDING, null))
            ?: if (prefs.getBoolean(OLD_KEY_QUICK_RAIL_COLLAPSED, false)) ToolbarHiding.Always else ToolbarHiding.Never,
        screenOf = prefs.getStringSet(KEY_SCREEN_OF, null)?.toSet().orEmpty(),
        screenPortrait = prefs.getBoolean(KEY_SCREEN_PORTRAIT, false),
    )

    fun save(value: MobileControlPrefs) {
        prefs.edit()
            .putString(KEY_TOUCH_MODE, value.touchMode.id)
            .putFloat(KEY_SENSITIVITY, value.sensitivity.coerceIn(0.25f, 3.0f))
            .putBoolean(KEY_NATURAL_SCROLL, value.naturalScroll)
            .putBoolean(KEY_HAPTIC, value.hapticFeedback)
            .putBoolean(KEY_KEEP_SCREEN_ON, value.keepScreenOn)
            .putBoolean(KEY_MOUSE_BUTTONS, value.showMouseButtons)
            .putString(KEY_TOOLBAR_HIDING, value.toolbarHiding.id)
            .remove(OLD_KEY_QUICK_RAIL_COLLAPSED)
            .putStringSet(KEY_SCREEN_OF, value.screenOf)
            .putBoolean(KEY_SCREEN_PORTRAIT, value.screenPortrait)
            .apply()
    }

    companion object {
        private const val KEY_TOUCH_MODE = "touch_mode"
        private const val KEY_SENSITIVITY = "sensitivity"
        private const val KEY_NATURAL_SCROLL = "natural_scroll"
        private const val KEY_HAPTIC = "haptic"
        private const val KEY_KEEP_SCREEN_ON = "keep_screen_on"
        private const val KEY_MOUSE_BUTTONS = "mouse_buttons"
        private const val KEY_TOOLBAR_HIDING = "toolbar_hiding"
        private const val KEY_SCREEN_OF = "screen_of"
        private const val KEY_SCREEN_PORTRAIT = "screen_portrait"

        /** Versions before the four-button rail kept "folded" here. */
        private const val OLD_KEY_QUICK_RAIL_COLLAPSED = "quick_rail_collapsed"
    }
}
