package com.uulan.app.model

import org.json.JSONArray
import org.json.JSONObject

/** The names shared with the desktop apps (crates/core/src/second_screen.rs). */
data class SecondScreenLabels(
    val control: String,
    val screen: String,
    /** Side code and name, in the order to offer them. */
    val sides: List<Pair<Int, String>>,
    /** Id (StreamSettings.secondScreenText) and name. */
    val textSizes: List<Pair<String, String>>,
) {
    companion object {
        fun fromJson(raw: String): SecondScreenLabels {
            val o = runCatching { JSONObject(raw) }.getOrDefault(JSONObject())
            fun <T> list(a: JSONArray?, f: (JSONObject) -> T): List<T> =
                (0 until (a?.length() ?: 0)).mapNotNull { a?.optJSONObject(it)?.let(f) }
            return SecondScreenLabels(
                control = o.optString("control"),
                screen = o.optString("screen"),
                sides = list(o.optJSONArray("sides")) { it.optInt("code") to it.optString("label") },
                textSizes = list(o.optJSONArray("text_sizes")) { it.optString("id") to it.optString("label") },
            )
        }
    }
}

/** What this screen says about itself, for the side it is on now. */
data class SecondScreenWords(
    /** At the edge where the pointer comes in (anywhere, if there is no such edge: side 0). */
    val enter: String,
    val handsOff: String,
    val inputOn: String,
) {
    companion object {
        fun fromJson(raw: String): SecondScreenWords? {
            val o = runCatching { JSONObject(raw) }.getOrNull() ?: return null
            return SecondScreenWords(
                enter = o.optString("enter"),
                handsOff = o.optString("hands_off"),
                inputOn = o.optString("input_on"),
            )
        }
    }
}

/** This phone as the second screen (副屏) of the computer it is connected to. */
data class SecondScreenState(
    /** Held upright; the monitor on the computer has this shape. */
    val portrait: Boolean = false,
    /** 0: not said yet, or the computer has no other display. */
    val side: Int = 0,
    val words: SecondScreenWords? = null,
)
