package com.uulan.app.core

import android.content.Context
import android.content.SharedPreferences
import com.uulan.app.BuildConfig
import org.json.JSONObject
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL

/** 比这台手机上装的版本新的 Android 版（见 crates/core/src/update.rs）。 */
data class AppUpdate(
    /** "0.2.0"；nightly 是提交号 "abc1234"。 */
    val version: String,
    val nightly: Boolean,
    /** 发布页，「前往下载」打开它。 */
    val url: String,
    val date: String,
    val notes: List<String>,
) {
    val label: String get() = if (nightly) "测试版 $version" else version

    /** 发布页上要下的文件。 */
    val asset: String get() = if (nightly) "uulan-android-nightly.apk" else "uulan-android-$version.apk"

    fun toJson(): JSONObject = JSONObject().apply {
        put("version", version)
        put("nightly", nightly)
        put("url", url)
        put("date", date)
        put("notes", org.json.JSONArray(notes))
    }

    companion object {
        fun fromJson(o: JSONObject): AppUpdate? {
            val version = o.optString("version")
            val url = o.optString("url")
            if (version.isEmpty() || url.isEmpty()) return null
            val notes = o.optJSONArray("notes")
            return AppUpdate(
                version = version,
                nightly = o.optBoolean("nightly"),
                url = url,
                date = o.optString("date"),
                notes = List(notes?.length() ?: 0) { notes!!.optString(it) }.filter { it.isNotBlank() },
            )
        }
    }
}

data class UpdateUiState(
    val checking: Boolean = false,
    val found: AppUpdate? = null,
    val error: String? = null,
    /** 上次查成功的时间（System.currentTimeMillis），0 = 还没查过。 */
    val checkedAt: Long = 0L,
    /** 「跳过这个版本」跳过的版本。 */
    val skipped: String = "",
    /** 「稍后」关掉的横幅，到下次启动 app 前不再出现。 */
    val dismissed: String? = null,
) {
    /** 有新版本、而且没被跳过：「关于」里一直显示。 */
    val offer: AppUpdate? get() = found?.takeIf { it.version != skipped }

    /** 设备页顶上的提示。 */
    val banner: AppUpdate? get() = offer?.takeIf { it.version != dismissed }
}

/**
 * 后台检查更新：打开 app 和回到前台时，离上次查成功超过 12 小时就去 GitHub 取一次发布列表，
 * 交给 Rust（uulan_core::update）判断。只读公开的发布信息，不带本机的任何信息。
 */
internal class UpdateStore(context: Context) {
    private val prefs: SharedPreferences =
        context.applicationContext.getSharedPreferences("uulan_update", Context.MODE_PRIVATE)

    /** 上次的结果；换了版本（装了新版）就作废，重新查。 */
    fun load(): UpdateUiState {
        val skipped = prefs.getString(KEY_SKIPPED, "").orEmpty()
        if (prefs.getString(KEY_CHECKED_VERSION, null) != BuildConfig.VERSION_NAME) {
            return UpdateUiState(skipped = skipped)
        }
        val found = prefs.getString(KEY_FOUND, null)
            ?.takeIf { it.isNotEmpty() }
            ?.let { runCatching { AppUpdate.fromJson(JSONObject(it)) }.getOrNull() }
        return UpdateUiState(found = found, checkedAt = prefs.getLong(KEY_CHECKED_AT, 0L), skipped = skipped)
    }

    fun saveResult(found: AppUpdate?, checkedAt: Long) {
        prefs.edit()
            .putString(KEY_CHECKED_VERSION, BuildConfig.VERSION_NAME)
            .putLong(KEY_CHECKED_AT, checkedAt)
            .putString(KEY_FOUND, found?.toJson()?.toString().orEmpty())
            .apply()
    }

    fun saveSkipped(version: String) {
        prefs.edit().putString(KEY_SKIPPED, version).apply()
    }

    companion object {
        private const val KEY_CHECKED_VERSION = "checked_version"
        private const val KEY_CHECKED_AT = "checked_at"
        private const val KEY_FOUND = "found"
        private const val KEY_SKIPPED = "skipped"

        /** 和 uulan_core::update::RELEASES_URL 一致。 */
        private const val RELEASES_URL = "https://api.github.com/repos/unsciorg/uulan/releases?per_page=40"

        /** 查成功后多久再查。 */
        const val INTERVAL_MS = 12L * 60 * 60 * 1000

        /** 查失败（没网、GitHub 限流）后，至少隔这么久再自动重试。 */
        const val RETRY_MS = 30L * 60 * 1000

        /** 取发布列表并判断；有新版返回它，已是最新返回 null，查不了抛 IOException（消息给用户看）。 */
        fun check(): AppUpdate? {
            val body = fetch()
            val out = JSONObject(UulanNative.updateCheck(body, "android", BuildConfig.VERSION_NAME))
            if (out.has("error")) throw IOException(out.optString("error"))
            return out.optJSONObject("update")?.let { AppUpdate.fromJson(it) }
        }

        private fun fetch(): String = try {
            val conn = (URL(RELEASES_URL).openConnection() as HttpURLConnection).apply {
                connectTimeout = 10_000
                readTimeout = 20_000
                setRequestProperty("Accept", "application/vnd.github+json")
                setRequestProperty("User-Agent", "uulan-update-check")
            }
            try {
                // 限流之类的错误页也读出来：Rust 看出它不是发布列表，会把开头带进错误消息里。
                val code = conn.responseCode
                val stream = if (code in 200..299) conn.inputStream else conn.errorStream
                stream?.bufferedReader()?.use { it.readText() } ?: "HTTP $code"
            } finally {
                conn.disconnect()
            }
        } catch (e: IOException) {
            throw IOException("连不上 GitHub（${e.message ?: e.javaClass.simpleName}）", e)
        }
    }
}
