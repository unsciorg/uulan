package com.uulan.app.core

/**
 * Callbacks invoked from native threads (`udp-rx` for frames, `viewer-events` for events).
 */
interface UulanCallback {
    /** [data] is a direct buffer over native memory, valid during this call only: copy it out. */
    fun onFrame(data: java.nio.ByteBuffer, frameId: Int, isKey: Boolean)

    fun onEvent(kind: Int, a: Int, b: Int, c: Int, d: Int, e: Int, data: ByteArray?)

    fun onClosed()
}

/**
 * JNI bridge to `libuulan_mobile.so` (`crates/mobile-ffi`).
 */
object UulanNative {
    init {
        System.loadLibrary("uulan_mobile")
    }

    const val EV_CURSOR_SHAPE = 1
    const val EV_CURSOR_SET = 2
    const val EV_CLIPBOARD = 3
    const val EV_PRIVACY = 4
    const val EV_STREAM_SIZE = 5
    const val EV_CLOSED = 6
    const val EV_CLIPBOARD_FILES = 7
    const val EV_NOTICE = 8
    const val EV_TRANSFER = 9
    const val EV_CHROMA = 10
    /** a = the side this second screen is on (0: the computer has no other display), data = SecondScreenWords. */
    const val EV_SECOND_SCREEN = 11

    /** EV_CLOSED flags in parameter `a`. */
    const val CLOSE_RETRY_RECOMMENDED = 1
    const val CLOSE_BY_HOST_BYE = 2

    const val OS_MAC = 0
    const val OS_WINDOWS = 1

    const val PRIVACY_OFF = 0
    const val PRIVACY_ON = 1
    const val PRIVACY_UNSUPPORTED = 2
    const val PRIVACY_DISPLAYS_OFF = 3
    const val PRIVACY_OFF_AT_HOST = 4

    /** netPrivacyMode: off, black cover (隐私屏), displays dark (熄屏). */
    const val PRIVACY_MODE_OFF = 0
    const val PRIVACY_MODE_COVER = 1
    const val PRIVACY_MODE_DISPLAYS_OFF = 2

    /** SessionInfo.caps: what the host can do (crates/core/src/proto.rs CAP_*). */
    const val CAP_PRIVACY_COVER = 1 shl 0
    const val CAP_PRIVACY_DISPLAYS_OFF = 1 shl 1
    const val CAP_SUPER_SCREEN = 1 shl 2
    const val CAP_PRIVACY_IMAGE = 1 shl 3
    const val CAP_SECURE_DESKTOP = 1 shl 4
    const val CAP_SMALL_PACKETS = 1 shl 5
    const val CAP_FILE_PULL = 1 shl 6
    const val CAP_VIRTUAL_DISPLAY = 1 shl 7
    const val CAP_INPUT_BLOCKED = 1 shl 8
    const val CAP_STREAM_RESIZE = 1 shl 9
    const val CAP_SECOND_SCREEN = 1 shl 12

    const val BUTTON_LEFT = 0
    const val BUTTON_RIGHT = 1
    const val BUTTON_MIDDLE = 2
    const val BUTTON_X1 = 3
    const val BUTTON_X2 = 4

    @JvmStatic external fun init(dataDir: String, downloadDir: String)

    @JvmStatic external fun discover(port: Int, savedJson: String?, timeoutMs: Int): String

    @JvmStatic external fun configLoad(): String

    @JvmStatic external fun configSave(json: String): Boolean

    @JvmStatic external fun combos(hostOs: Int): String

    /** An Android KEYCODE_* -> PC Set-1 scancode, 0 if none (crates/core/src/keymap.rs). */
    @JvmStatic external fun keyFromAndroid(keyCode: Int): Int

    /** A typed character -> its scancode, with 0x10000 set when it needs Shift; 0 if none. */
    @JvmStatic external fun keyForChar(ch: Int): Int

    @JvmStatic external fun streamOptions(): String

    /**
     * 检查更新：[releasesJson] 是 GitHub 发布列表（自己取），[channel] "android"，[current] 是
     * BuildConfig.VERSION_NAME。{"update": {...} | null} 或 {"error": "..."}。
     */
    @JvmStatic external fun updateCheck(releasesJson: String, channel: String, current: String): String

    @JvmStatic external fun buildParams(
        settingsJson: String,
        password: String,
        displayId: Int,
        nativeW: Int,
        nativeH: Int,
        hevcAvailable: Boolean,
    ): String

    /** [buildParams] for being the second screen (副屏) of a computer: [screenW]×[screenH] held the way it is now. */
    @JvmStatic external fun secondScreenParams(
        settingsJson: String,
        password: String,
        hostOs: Int,
        screenW: Int,
        screenH: Int,
        scale: Int,
        deviceName: String,
        hevcAvailable: Boolean,
    ): String

    /** What the two ways to use a computer are called, the sides and the text sizes (SecondScreenLabels). */
    @JvmStatic external fun secondScreenLabels(): String

    /** Whether touches, the mouse and the keyboard here work the host. */
    @JvmStatic external fun netSetInput(handle: Long, on: Boolean)

    @JvmStatic external fun netMoveSecondScreen(handle: Long, side: Int)

    /** The person ended it: before netClose, so that the computer takes the display away at once. */
    @JvmStatic external fun netEndSecondScreen(handle: Long)

    @JvmStatic external fun netConnect(paramsJson: String): Long

    @JvmStatic external fun netInfo(handle: Long): String

    @JvmStatic external fun netStart(handle: Long, callback: UulanCallback)

    @JvmStatic external fun netClose(handle: Long)

    /**
     * Closes it to connect again right away: the host's privacy screen stays as it is meanwhile.
     * Returns `resume` for that netConnect's parameters.
     */
    @JvmStatic external fun netLeave(handle: Long): String

    @JvmStatic external fun netFree(handle: Long)

    @JvmStatic external fun netKey(handle: Long, scancode: Int, down: Boolean)

    @JvmStatic external fun netIsPaste(handle: Long, scancode: Int): Boolean

    @JvmStatic external fun netMouseMove(handle: Long, x: Int, y: Int)

    @JvmStatic external fun netMouseRelative(handle: Long, dx: Int, dy: Int)

    @JvmStatic external fun netMouseButton(
        handle: Long,
        button: Int,
        down: Boolean,
        x: Int,
        y: Int,
        here: Boolean,
    )

    @JvmStatic external fun netScroll(handle: Long, dx: Int, dy: Int, precise: Boolean)

    @JvmStatic external fun netReleaseAll(handle: Long)

    @JvmStatic external fun netClipboard(handle: Long, text: String)

    @JvmStatic external fun netClipboardFiles(handle: Long, clipJson: String)

    @JvmStatic external fun netWithdrawClipboardFiles(handle: Long)

    @JvmStatic external fun netViewport(handle: Long, w: Int, h: Int)

    @JvmStatic external fun netVisible(handle: Long, visible: Boolean)

    @JvmStatic external fun netPrivacy(handle: Long, on: Boolean)

    /** PRIVACY_MODE_*; the answer is EV_PRIVACY (a = state, data = what to tell the user). */
    @JvmStatic external fun netPrivacyMode(handle: Long, mode: Int)

    /** 超级屏's sizes: JSON [{index, label, width, height, scale}] (0 x 0: this phone's screen). */
    @JvmStatic external fun superScreens(hostOs: Int): String

    /** Picks 超级屏 size [index] (picked again: off); returns the note to show. */
    @JvmStatic external fun netSuperScreen(handle: Long, index: Int): String

    /** The index of the 超级屏 size that is on, or -1. */
    @JvmStatic external fun netSuperScreenCurrent(handle: Long): Int

    /** Syncs the viewer's saved privacy-screen picture to the host (live-updates if shown). */
    @JvmStatic external fun netSyncPrivacyImage(handle: Long)

    /** Saves or clears (null/empty) the viewer's privacy-screen picture; null = ok, else error text. */
    @JvmStatic external fun setPrivacyImage(data: ByteArray?): String?

    @JvmStatic external fun hasPrivacyImage(): Boolean

    @JvmStatic external fun netFilePull(handle: Long)

    @JvmStatic external fun netRequestKeyframe(handle: Long, throttled: Boolean)

    /** Writes `[frames, bytes, rttUs]` into [outStats] (length >= 3). */
    @JvmStatic external fun netStats(handle: Long, outStats: LongArray): Boolean

    /** Writes `[rate, channels]` into [outFmt] (length >= 2). */
    @JvmStatic external fun netAudioFormat(handle: Long, outFmt: IntArray): Boolean

    /** Fills up to [n] interleaved samples into [outPcm]; returns number of real samples. */
    @JvmStatic external fun netAudioPop(handle: Long, outPcm: ShortArray, n: Int, prebufferMs: Int): Int

    @JvmStatic external fun clipDecode(data: ByteArray): String?

    /** Returns null on success, or error message on failure. */
    @JvmStatic external fun viewerFileConnect(viewer: Long, host: String, port: Int, token: Int): String?

    @JvmStatic external fun viewerFileClose(viewer: Long)

    @JvmStatic external fun viewerBindNet(viewer: Long, handle: Long)

    @JvmStatic external fun viewerOfferFiles(viewer: Long, pathsJson: String): String?

    @JvmStatic external fun viewerClearFiles(viewer: Long)

    /** A picture copied here (PNG): the clip JSON to announce with netClipboardFiles, null when too big. */
    @JvmStatic external fun viewerOfferImage(viewer: Long, png: ByteArray): String?

    @JvmStatic external fun filesListDir(viewer: Long, path: String, hidden: Boolean): String

    @JvmStatic external fun filesDownload(viewer: Long, pathsJson: String): Boolean

    @JvmStatic external fun filesSend(viewer: Long, pathsJson: String): Boolean

    @JvmStatic external fun filesFetch(viewer: Long, clip: Int): String

    @JvmStatic external fun filesListClip(viewer: Long, clip: Int): String

    @JvmStatic external fun filesCancelSend(viewer: Long): Boolean

    @JvmStatic external fun filesCancelRecv(viewer: Long): Boolean

    @JvmStatic external fun filesCancelAll(viewer: Long): Boolean

    @JvmStatic external fun filesTransferStatus(viewer: Long): String
}
