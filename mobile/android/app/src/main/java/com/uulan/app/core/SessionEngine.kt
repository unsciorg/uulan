package com.uulan.app.core

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ColorSpace
import android.hardware.display.DisplayManager
import android.media.MediaFormat
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.os.Build
import android.os.SystemClock
import android.provider.OpenableColumns
import android.provider.Settings
import android.view.Display
import com.uulan.app.input.DisplaySwitcher
import android.view.Surface
import com.uulan.app.input.Keys
import com.uulan.app.input.PictureRequest
import com.uulan.app.media.AudioPlayer
import com.uulan.app.media.DeviceCodecSummary
import com.uulan.app.media.DeviceCodecs
import com.uulan.app.media.VideoDecoder
import com.uulan.app.model.AddressParser
import com.uulan.app.model.AppConfig
import com.uulan.app.model.DiscoveredHost
import com.uulan.app.model.MobileControlPrefs
import com.uulan.app.model.MobilePrefsStore
import com.uulan.app.model.RemoteCombo
import com.uulan.app.model.RemoteDirListing
import com.uulan.app.model.SavedHost
import com.uulan.app.model.SecondScreenLabels
import com.uulan.app.model.SecondScreenState
import com.uulan.app.model.SecondScreenWords
import com.uulan.app.model.SessionInfo
import com.uulan.app.model.StatsSnapshot
import com.uulan.app.model.StreamSettings
import com.uulan.app.model.TransferItem
import com.uulan.app.model.UiConfig
import com.uulan.app.service.FileTransferService
import com.uulan.app.service.SessionService
import com.uulan.app.service.WifiLatency
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.net.Inet4Address
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicLong

data class RemoteCursor(
    val id: Int,
    val hotX: Int,
    val hotY: Int,
    val bitmap: Bitmap?,
)

data class ActiveSessionState(
    val info: SessionInfo,
    val host: String,
    val port: Int,
    val password: String,
    val nativeWidth: Int,
    val nativeHeight: Int,
    val settings: StreamSettings,
    val reconnecting: Boolean = false,
    val privacyOn: Boolean = false,
    /** 熄屏: the host's displays are dark. */
    val displaysOff: Boolean = false,
    val privacySupported: Boolean = true,
    /** 超级屏: the index (see SessionEngine.superScreens) that is on, or -1. */
    val superScreen: Int = -1,
    val gameMode: Boolean = false,
    /** 仅观看: the picture goes on, nothing is sent to the host. */
    val viewOnly: Boolean = false,
    val combos: List<RemoteCombo> = emptyList(),
    val stats: StatsSnapshot = StatsSnapshot(),
    val transfers: List<TransferItem> = emptyList(),
    val notice: String? = null,
    val streamWidth: Int = info.width,
    val streamHeight: Int = info.height,
    /** This phone is the computer's second screen (副屏) instead of controlling it. */
    val secondScreen: SecondScreenState? = null,
)

data class MainUiState(
    val config: AppConfig = AppConfig(),
    val mobilePrefs: MobileControlPrefs = MobileControlPrefs(),
    val discovered: List<DiscoveredHost> = emptyList(),
    val discovering: Boolean = false,
    val connecting: Boolean = false,
    val connectError: String? = null,
    val codecSummary: DeviceCodecSummary? = null,
    val session: ActiveSessionState? = null,
    val hasPrivacyImage: Boolean = false,
    val privacyImageMessage: String? = null,
    val update: UpdateUiState = UpdateUiState(),
)

class SessionEngine private constructor(context: Context) {
    private val appContext = context.applicationContext
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val mainHandler = Handler(Looper.getMainLooper())
    private val mobileStore = MobilePrefsStore(appContext)
    private val updateStore = UpdateStore(appContext)
    private val wifiLatency = WifiLatency(appContext)
    private val clipboardManager = appContext.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager

    // Received files go to Download/uulan. Android 8-9 only allow that with a storage
    // permission this app doesn't ask for, and Android 10 only with requestLegacyExternalStorage:
    // when the folder can't be written, the app's own Download folder instead (no permission).
    private val downloadDir: File = run {
        val public = File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "uulan")
        public.mkdirs()
        if (public.isDirectory && public.canWrite()) {
            public
        } else {
            (appContext.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: File(appContext.filesDir, "Download"))
                .apply { mkdirs() }
        }
    }

    private val _state = MutableStateFlow(
        MainUiState(
            mobilePrefs = mobileStore.load(),
            update = updateStore.load(),
        ),
    )
    val state: StateFlow<MainUiState> = _state.asStateFlow()

    private val _cursor = MutableStateFlow(RemoteCursor(0, 0, 0, null))
    val cursor: StateFlow<RemoteCursor> = _cursor.asStateFlow()

    @Volatile var videoDecoder: VideoDecoder? = null
        private set

    private var audioPlayer: AudioPlayer? = null
    private val handleRef = AtomicLong(0L)
    private var activeViewerId: Long = 0L
    private var fileConnected: Boolean = false
    private val cursorCache = ConcurrentHashMap<Int, RemoteCursor>()
    private var statsJob: Job? = null
    private var noticeJob: Job? = null
    @Volatile private var lastUpdateAttempt = 0L

    @Volatile private var lastRemoteClipboardText: String? = null
    /** Counts what the host copied: a picture still being fetched is dropped when it moves on. */
    private val hostClipGen = java.util.concurrent.atomic.AtomicLong(0)
    /** The picture copied on the host that we put on the clipboard / the last one sent: not sent (again). */
    @Volatile private var lastClipImageUri: Uri? = null
    /** What the picture is asked for at (PictureRequest): kept for the next connection too. */
    @Volatile private var viewportWidth: Int = 0
    @Volatile private var viewportHeight: Int = 0
    /** Where it is shown: the view and its zoom. */
    @Volatile private var viewSize: Pair<Int, Int> = 0 to 0
    @Volatile private var viewZoom: Float = 1f
    @Volatile private var closingEpoch: Long = 0L
    @Volatile private var connectEpoch: Long = 0L
    @Volatile private var reconnectEpoch: Long = 0L
    @Volatile private var intentionalClose = false
    @Volatile private var appInForeground = true
    @Volatile private var lastAutoReconnectAtMs: Long = 0L
    @Volatile private var pendingAutoReconnectReason: String? = null
    private val configSaveLock = Any()

    private var lastStatFrames = 0L
    private var lastStatBytes = 0L
    private var lastStatAt = 0L

    init {
        scope.launch {
            runCatching {
                UulanNative.init(appContext.filesDir.absolutePath, downloadDir.absolutePath)
                cleanStagedSendFiles()
                val loadedRaw = AppConfig.fromJsonString(UulanNative.configLoad())
                val codecs = DeviceCodecs.inspect()
                val loaded = sanitizeLoadedConfig(loadedRaw, codecs)
                if (loaded != loadedRaw) {
                    runCatching { UulanNative.configSave(loaded.toJsonString()) }
                }
                val hasImg = runCatching { UulanNative.hasPrivacyImage() }.getOrDefault(false)
                _state.update { it.copy(config = loaded, codecSummary = codecs, hasPrivacyImage = hasImg) }
                refreshDiscovery()
            }
        }
    }

    fun refreshDiscovery() {
        if (_state.value.discovering) return
        _state.update { it.copy(discovering = true) }
        scope.launch {
            val wifi = appContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            val lock = runCatching { wifi?.createMulticastLock("uulan:discover") }.getOrNull()
            runCatching { lock?.acquire() }
            try {
                val savedList = JSONArray().apply {
                    _state.value.config.hosts.forEach { h ->
                        put(JSONObject().apply {
                            put("addr", h.addr)
                            put("port", h.port)
                        })
                    }
                    lanProbeAddresses(wifi).forEach { addr ->
                        put(JSONObject().apply {
                            put("addr", addr)
                            put("port", 0)
                        })
                    }
                }
                val raw = runCatching { UulanNative.discover(0, savedList.toString(), 1000) }.getOrDefault("[]")
                val list = DiscoveredHost.listFromJson(raw)
                _state.update { it.copy(discovered = list, discovering = false) }
            } finally {
                runCatching { if (lock?.isHeld == true) lock.release() }
            }
        }
    }

    /**
     * Collects subnet broadcast and /24 unicast addresses for active non-VPN Wi-Fi/Ethernet
     * interfaces. On Android 11+ with a VPN (e.g. Tailscale) active, getifaddrs() is restricted
     * and limited broadcasts go into tun0, while direct LAN subnet probes still reach wlan0.
     */
    @Suppress("DEPRECATION")
    private fun lanProbeAddresses(wifi: WifiManager?): Set<String> {
        val out = linkedSetOf<String>()
        fun addSubnet(ip: Int, prefix: Int) {
            val o0 = (ip ushr 24) and 0xFF
            val o1 = (ip ushr 16) and 0xFF
            if (o0 == 127 || (o0 == 169 && o1 == 254)) return
            fun fmt(v: Int) = "${(v ushr 24) and 0xFF}.${(v ushr 16) and 0xFF}.${(v ushr 8) and 0xFF}.${v and 0xFF}"
            out.add(fmt(ip or (-1 shl (32 - prefix)).inv()))
            if (o0 == 10 || (o0 == 172 && o1 in 16..31) || (o0 == 192 && o1 == 168)) {
                val net24 = ip and 0xFFFFFF00.toInt()
                val self = ip and 0xFF
                for (h in 1..254) if (h != self) out.add(fmt(net24 or h))
            }
        }

        val cm = appContext.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
        cm?.allNetworks?.forEach { net ->
            val caps = cm.getNetworkCapabilities(net) ?: return@forEach
            if (!caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)) return@forEach
            if (!caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) &&
                !caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
            ) return@forEach
            cm.getLinkProperties(net)?.linkAddresses?.forEach { la ->
                val addr = la.address as? Inet4Address ?: return@forEach
                if (la.prefixLength !in 1..30) return@forEach
                val b = addr.address
                val ip = ((b[0].toInt() and 0xFF) shl 24) or ((b[1].toInt() and 0xFF) shl 16) or
                    ((b[2].toInt() and 0xFF) shl 8) or (b[3].toInt() and 0xFF)
                addSubnet(ip, la.prefixLength)
            }
        }
        if (out.isEmpty()) {
            val le = runCatching { wifi?.connectionInfo?.ipAddress ?: 0 }.getOrDefault(0)
            if (le != 0) {
                addSubnet(Integer.reverseBytes(le), 24)
            }
        }
        return out
    }

    fun hevcAvailable(): Boolean =
        _state.value.codecSummary?.hevcAvailable ?: DeviceCodecs.hasHardwareHevc()

    fun hevc444Supported(): Boolean =
        _state.value.codecSummary?.hevc444Available ?: DeviceCodecs.hasHardwareHevc444()

    private fun sanitizeLoadedConfig(raw: AppConfig, codecs: DeviceCodecSummary): AppConfig {
        val next = sanitizeSettings(raw.settings, codecs.hevc444Available, codecs.hevcAvailable)
        return if (next == raw.settings) raw else raw.copy(settings = next)
    }

    private fun sanitizeSettings(
        settings: StreamSettings,
        hevc444Available: Boolean = hevc444Supported(),
        hevcAvail: Boolean = hevcAvailable(),
    ): StreamSettings {
        var next = settings
        if (!hevcAvail && next.codec == com.uulan.app.model.CodecPref.Hevc) {
            next = next.copy(codec = com.uulan.app.model.CodecPref.Auto)
        }
        val allow444 = hevc444Available && next.codec != com.uulan.app.model.CodecPref.H264
        if (!allow444 && next.chroma444) {
            next = next.copy(chroma444 = false)
        }
        return next
    }

    fun updateSettings(transform: (StreamSettings) -> StreamSettings) {
        val nextSettings = sanitizeSettings(transform(_state.value.config.settings))
        val next = _state.value.config.copy(settings = nextSettings)
        saveConfig(next)
    }

    fun updateUiConfig(transform: (UiConfig) -> UiConfig) {
        val next = _state.value.config.copy(ui = transform(_state.value.config.ui))
        saveConfig(next)
    }

    fun updateMobilePrefs(transform: (MobileControlPrefs) -> MobileControlPrefs) {
        val next = transform(_state.value.mobilePrefs)
        mobileStore.save(next)
        _state.update { it.copy(mobilePrefs = next) }
    }

    fun removeSavedHost(host: SavedHost) {
        val nextHosts = _state.value.config.hosts.filterNot { it.addr == host.addr && it.port == host.port }
        saveConfig(_state.value.config.copy(hosts = nextHosts))
    }

    fun clearConnectError() {
        _state.update { it.copy(connectError = null) }
    }

    // ---- 检查更新 ----

    /**
     * 回到前台时调用：离上次查成功超过 12 小时就在后台查一次（失败的话隔 30 分钟再试）。
     * [force] 是「关于」里手动点的，不看间隔。
     */
    fun checkUpdates(force: Boolean = false) {
        val cur = _state.value.update
        if (cur.checking) return
        val sinceAttempt = SystemClock.elapsedRealtime() - lastUpdateAttempt
        if (!force) {
            val sinceCheck = System.currentTimeMillis() - cur.checkedAt
            if (cur.checkedAt != 0L && sinceCheck in 0 until UpdateStore.INTERVAL_MS) return
            if (lastUpdateAttempt != 0L && sinceAttempt < UpdateStore.RETRY_MS) return
        }
        lastUpdateAttempt = SystemClock.elapsedRealtime()
        _state.update { it.copy(update = it.update.copy(checking = true)) }
        scope.launch {
            val result = runCatching { UpdateStore.check() }
            val at = System.currentTimeMillis()
            result.onSuccess { updateStore.saveResult(it, at) }
            _state.update { s ->
                val u = s.update
                s.copy(
                    update = result.fold(
                        onSuccess = { u.copy(checking = false, found = it, error = null, checkedAt = at) },
                        onFailure = { u.copy(checking = false, error = it.message ?: it.javaClass.simpleName) },
                    ),
                )
            }
        }
    }

    /** 「跳过这个版本」：这个版本不再提示，更新的版本出来时照常提示。 */
    fun skipUpdate() {
        val version = _state.value.update.offer?.version ?: return
        updateStore.saveSkipped(version)
        _state.update { it.copy(update = it.update.copy(skipped = version)) }
    }

    /** 「稍后」：关掉设备页的提示，下次启动 app 再说；「关于」里还看得到。 */
    fun dismissUpdate() {
        val version = _state.value.update.banner?.version ?: return
        _state.update { it.copy(update = it.update.copy(dismissed = version)) }
    }

    private fun saveConfig(config: AppConfig) {
        _state.update { it.copy(config = config) }
        scope.launch {
            synchronized(configSaveLock) {
                runCatching { UulanNative.configSave(_state.value.config.toJsonString()) }
            }
        }
    }

    fun cancelConnecting() {
        connectEpoch++
        _state.update { it.copy(connecting = false) }
    }

    fun clearPrivacyImageMessage() {
        _state.update { it.copy(privacyImageMessage = null) }
    }

    fun savedPasswordFor(addr: String, port: Int): String =
        _state.value.config.hosts.firstOrNull { it.addr == addr && it.port == port }?.password.orEmpty()

    fun connectEndpoint(
        rawAddr: String,
        password: String,
        rememberPassword: Boolean,
        hostNameHint: String = "",
        displayId: Int? = null,
        nativeWidth: Int = 0,
        nativeHeight: Int = 0,
        presetSettings: StreamSettings? = null,
        secondScreen: SecondScreenState? = null,
    ) {
        val parsed = AddressParser.parseHostPort(rawAddr) ?: run {
            _state.update { it.copy(connectError = "地址格式无效，请使用 IP 或 IP:端口") }
            return
        }
        if (password.isEmpty()) {
            _state.update { it.copy(connectError = "请输入连接密码") }
            return
        }
        val baseSettings = sanitizeSettings(presetSettings ?: _state.value.config.settings)
        val savedDisplayId = displayId ?: _state.value.config.hosts
            .firstOrNull { it.addr == parsed.host && it.port == parsed.port }?.displayId ?: 0
        val discoveredMatch = _state.value.discovered.firstOrNull { it.addr == parsed.host && it.port == parsed.port }
        val resolvedNative = if (nativeWidth > 0 && nativeHeight > 0) {
            nativeWidth to nativeHeight
        } else {
            val pickedDisp = discoveredMatch?.displays?.firstOrNull { it.id == savedDisplayId }
            if (pickedDisp != null && pickedDisp.width > 0 && pickedDisp.height > 0) {
                pickedDisp.width to pickedDisp.height
            } else {
                discoveredMatch?.primaryDisplaySize ?: (0 to 0)
            }
        }
        connectInternal(
            host = parsed.host,
            port = parsed.port,
            password = password,
            rememberPassword = rememberPassword,
            hostNameHint = hostNameHint,
            displayId = savedDisplayId,
            nativeWidth = resolvedNative.first,
            nativeHeight = resolvedNative.second,
            settings = baseSettings,
            secondScreen = secondScreen,
        )
    }

    private fun connectInternal(
        host: String,
        port: Int,
        password: String,
        rememberPassword: Boolean,
        hostNameHint: String,
        displayId: Int,
        nativeWidth: Int,
        nativeHeight: Int,
        settings: StreamSettings,
        secondScreen: SecondScreenState?,
    ) {
        if (_state.value.connecting) return
        val epoch = ++connectEpoch
        lastAutoReconnectAtMs = 0L
        pendingAutoReconnectReason = null
        _state.update { it.copy(connecting = true, connectError = null) }

        scope.launch {
            val hevcAvail = _state.value.codecSummary?.hevcAvailable ?: DeviceCodecs.hasHardwareHevc()
            val opened = openConnection(
                host = host,
                port = port,
                password = password,
                displayId = displayId,
                nativeWidth = nativeWidth,
                nativeHeight = nativeHeight,
                settings = settings,
                hevcAvailable = hevcAvail,
                viewportW = viewportWidth,
                viewportH = viewportHeight,
                secondScreen = secondScreen,
            )
            opened.fold(
                onSuccess = { (handle, info) ->
                    if (connectEpoch != epoch) {
                        runCatching { UulanNative.netClose(handle) }
                        runCatching { UulanNative.netFree(handle) }
                        return@launch
                    }
                    val combos = loadCombos(info.hostOs)
                    val updatedHosts = updateSavedHosts(
                        existing = _state.value.config.hosts,
                        host = host,
                        port = port,
                        name = info.hostName.ifBlank { hostNameHint.ifBlank { host } },
                        password = if (rememberPassword) password else "",
                        displayId = if (secondScreen != null) displayId else info.displayId,
                        os = info.hostOs,
                    )
                    val newConfig = _state.value.config.copy(settings = settings, hosts = updatedHosts)
                    saveConfig(newConfig)
                    updateMobilePrefs { it.used("$host:$port", secondScreen) }

                    installSession(
                        handle = handle,
                        info = info,
                        host = host,
                        port = port,
                        password = password,
                        nativeWidth = nativeWidth,
                        nativeHeight = nativeHeight,
                        settings = settings,
                        combos = combos,
                        secondScreen = secondScreen,
                    )
                    _state.update { it.copy(connecting = false, connectError = null) }
                    syncLocalClipboardIfChanged()
                },
                onFailure = { err ->
                    if (connectEpoch != epoch) return@launch
                    _state.update {
                        it.copy(
                            connecting = false,
                            connectError = err.message ?: "连接失败",
                        )
                    }
                },
            )
        }
    }

    private fun openConnection(
        host: String,
        port: Int,
        password: String,
        displayId: Int,
        nativeWidth: Int,
        nativeHeight: Int,
        settings: StreamSettings,
        hevcAvailable: Boolean,
        viewportW: Int,
        viewportH: Int,
        cursorInVideoOverride: Boolean? = null,
        resume: String? = null,
        secondScreen: SecondScreenState? = null,
    ): Result<Pair<Long, SessionInfo>> = runCatching {
        val hevc444Avail = hevc444Supported()
        val effectiveSettings = sanitizeSettings(settings, hevc444Avail, hevcAvailable)
        if (secondScreen != null) {
            val (w, h, scale) = ownScreen(secondScreen.portrait)
            val params = UulanNative.secondScreenParams(
                effectiveSettings.toJson().toString(),
                password,
                hostOsOf(host, port),
                w,
                h,
                scale,
                deviceName(),
                hevcAvailable,
            )
            // (Ctrl and Command: see below.)
            return@runCatching open(JSONObject(params).put("host", host).put("port", port).put("swap_ctrl_cmd", false))
        }
        val effectiveCursorInVideo = cursorInVideoOverride ?: effectiveSettings.cursorInVideo
        val baseParamsJson = UulanNative.buildParams(
            effectiveSettings.toJson().toString(),
            password,
            displayId,
            nativeWidth,
            nativeHeight,
            hevcAvailable,
        )
        val merged = runCatching { JSONObject(baseParamsJson) }.getOrElse {
            JSONObject(
                effectiveSettings.toConnectParamsJson(
                    host = host,
                    port = port,
                    password = password,
                    displayId = displayId,
                    nativeWidth = nativeWidth,
                    nativeHeight = nativeHeight,
                    hevcAvailable = hevcAvailable,
                    viewportW = viewportW,
                    viewportH = viewportH,
                    cursorInVideoOverride = effectiveCursorInVideo,
                ),
            )
        }.apply {
            put("host", host)
            put("port", port)
            put("password", password)
            put("display_id", displayId)
            put("cursor_in_video", effectiveCursorInVideo)
            // Every key is sent as what it is to the host: the setting is for a real keyboard, and
            // SessionSurfaceView goes by it. Swapped here too, the on-screen ⌘ and ⌃ (shortcuts,
            // 展示所有窗口, pasting text) came out as each other.
            put("swap_ctrl_cmd", false)
            put("viewport_w", viewportW)
            put("viewport_h", viewportH)
            localScreen()?.let { (w, h, scale) ->
                put("screen_w", w)
                put("screen_h", h)
                put("screen_scale", scale)
            }
            resume?.let { put("resume", it) }
        }
        open(merged)
    }

    private fun open(params: JSONObject): Pair<Long, SessionInfo> {
        val handle = UulanNative.netConnect(params.toString())
        val infoRaw = UulanNative.netInfo(handle)
        val info = SessionInfo.fromJson(infoRaw) ?: run {
            UulanNative.netClose(handle)
            UulanNative.netFree(handle)
            error("无法解析会话握手信息")
        }
        return handle to info
    }

    /** UulanNative.OS_*: a second screen's monitor is made for the system that draws on it. */
    private fun hostOsOf(host: String, port: Int): Int {
        val s = _state.value
        s.discovered.firstOrNull { it.addr == host && it.port == port }?.let { return it.os }
        s.config.hosts.firstOrNull { it.addr == host && it.port == port }?.os?.let { return it }
        // Typed in and never connected to: ask it.
        val ask = JSONArray().put(JSONObject().put("addr", host).put("port", port))
        return runCatching { DiscoveredHost.listFromJson(UulanNative.discover(0, ask.toString(), 700)) }.getOrDefault(emptyList())
            .firstOrNull { it.addr == host && it.port == port }?.os ?: UulanNative.OS_MAC
    }

    /** What the computer calls this phone's monitor. */
    private fun deviceName(): String =
        runCatching { Settings.Global.getString(appContext.contentResolver, Settings.Global.DEVICE_NAME) }.getOrNull()
            ?.takeIf { it.isNotBlank() } ?: Build.MODEL

    /**
     * The part of this phone's screen a second screen fills, held that way: physical pixels less the
     * camera's strip (a desktop has its menus in the corners), and the density in percent.
     */
    @Suppress("DEPRECATION")
    private fun ownScreen(portrait: Boolean): Triple<Int, Int, Int> {
        val (long, short, scale) = localScreen() ?: Triple(1920, 1080, 200)
        val display = (appContext.getSystemService(Context.DISPLAY_SERVICE) as DisplayManager).getDisplay(Display.DEFAULT_DISPLAY)
        val cut = if (Build.VERSION.SDK_INT >= 29) display?.cutout else null
        var (atEnds, atSides) = 0 to 0
        if (cut != null) {
            val (vertical, horizontal) = (cut.safeInsetTop + cut.safeInsetBottom) to (cut.safeInsetLeft + cut.safeInsetRight)
            val upright = display!!.rotation.let { it == Surface.ROTATION_0 || it == Surface.ROTATION_180 } ==
                display.mode.let { it.physicalHeight >= it.physicalWidth }
            if (upright) { atEnds = vertical; atSides = horizontal } else { atEnds = horizontal; atSides = vertical }
        }
        val (l, s) = (long - atEnds) to (short - atSides)
        return if (portrait) Triple(s, l, scale) else Triple(l, s, scale)
    }

    /**
     * This phone's screen for Hello: physical pixels, landscape (sessions are watched sideways),
     * and its density in percent. A Mac host with no display of its own makes a virtual one
     * this size.
     */
    private fun localScreen(): Triple<Int, Int, Int>? = runCatching {
        val dm = appContext.getSystemService(Context.DISPLAY_SERVICE) as DisplayManager
        val display = dm.getDisplay(Display.DEFAULT_DISPLAY) ?: return@runCatching null
        val mode = display.mode
        val (w, h) = maxOf(mode.physicalWidth, mode.physicalHeight) to minOf(mode.physicalWidth, mode.physicalHeight)
        val scale = (appContext.resources.displayMetrics.density * 100).toInt().coerceAtLeast(100)
        if (w > 0 && h > 0) Triple(w, h, scale) else null
    }.getOrNull()

    private fun installSession(
        handle: Long,
        info: SessionInfo,
        host: String,
        port: Int,
        password: String,
        nativeWidth: Int,
        nativeHeight: Int,
        settings: StreamSettings,
        combos: List<RemoteCombo>,
        gameMode: Boolean = false,
        secondScreen: SecondScreenState? = null,
    ) {
        val viewOnly = _state.value.session?.viewOnly == true
        teardownMediaAndNet()
        intentionalClose = false
        val epoch = ++closingEpoch
        handleRef.set(handle)
        activeViewerId = info.token.toLong() and 0xFFFFFFFFL
        fileConnected = false
        cursorCache.clear()
        _cursor.value = RemoteCursor(0, 0, 0, null)
        lastStatFrames = 0L
        lastStatBytes = 0L
        lastStatAt = SystemClock.elapsedRealtime()

        val decoder = VideoDecoder(
            onRequestKeyframe = { throttled ->
                val h = handleRef.get()
                if (h != 0L) UulanNative.netRequestKeyframe(h, throttled)
            },
            onSize = { w, h ->
                _state.update { s ->
                    val sess = s.session ?: return@update s
                    s.copy(
                        session = sess.copy(
                            streamWidth = w,
                            streamHeight = h,
                            stats = sess.stats.copy(width = w, height = h),
                        ),
                    )
                }
            },
        ).apply {
            configureStream(info.hevc, info.fps)
        }
        videoDecoder = decoder

        if (info.audio && settings.audio) {
            audioPlayer = AudioPlayer(handle)
        }

        UulanNative.viewerBindNet(activeViewerId, handle)
        val callback = object : UulanCallback {
            override fun onFrame(data: java.nio.ByteBuffer, frameId: Int, isKey: Boolean) {
                if (handleRef.get() != handle) return
                videoDecoder?.enqueueFrame(data, frameId, isKey, info.hevc, info.fps)
            }

            override fun onEvent(kind: Int, a: Int, b: Int, c: Int, d: Int, e: Int, data: ByteArray?) {
                if (handleRef.get() != handle) return
                handleEvent(kind, a, b, c, d, e, data, epoch)
            }

            override fun onClosed() {
                // Handled by EV_CLOSED or explicit close.
            }
        }
        if (secondScreen != null) UulanNative.netSetInput(handle, settings.secondScreenInput)
        _state.update {
            it.copy(
                session = ActiveSessionState(
                    info = info,
                    host = host,
                    port = port,
                    password = password,
                    nativeWidth = nativeWidth,
                    nativeHeight = nativeHeight,
                    settings = settings,
                    gameMode = gameMode,
                    viewOnly = viewOnly,
                    combos = combos,
                    stats = StatsSnapshot(
                        width = info.width,
                        height = info.height,
                        codecLabel = info.codecLabel,
                        fps = info.fps,
                    ),
                    secondScreen = secondScreen,
                ),
            )
        }
        // After the state is there: the first events say what goes into it.
        UulanNative.netStart(handle, callback)

        mainHandler.post {
            SessionService.start(appContext, info.hostName.ifBlank { host }, secondScreen != null)
            wifiLatency.hold(true)
        }
        startStatsPolling(handle)
        // Another codec or frame rate: this phone may decode more now, or less.
        requestPictureSize(info)
    }

    private fun startStatsPolling(handle: Long) {
        statsJob?.cancel()
        statsJob = scope.launch {
            val out = LongArray(3)
            while (handleRef.get() == handle) {
                delay(500)
                if (handleRef.get() != handle) break
                if (UulanNative.netStats(handle, out)) {
                    val now = SystemClock.elapsedRealtime()
                    val dtMs = (now - lastStatAt).coerceAtLeast(1L)
                    val dFrames = (out[0] - lastStatFrames).coerceAtLeast(0L)
                    val dBytes = (out[1] - lastStatBytes).coerceAtLeast(0L)
                    val fps = if (lastStatAt > 0L) ((dFrames * 1000.0) / dtMs).toInt() else 0
                    val mbps = if (lastStatAt > 0L) (dBytes * 8.0) / (dtMs * 1000.0) else 0.0
                    lastStatFrames = out[0]
                    lastStatBytes = out[1]
                    lastStatAt = now
                    val rttMs = (out[2] / 1000L).toInt()
                    val decMs = videoDecoder?.decodeMs ?: 0.0
                    _state.update { s ->
                        val sess = s.session ?: return@update s
                        s.copy(
                            session = sess.copy(
                                stats = sess.stats.copy(
                                    width = sess.streamWidth,
                                    height = sess.streamHeight,
                                    codecLabel = sess.info.codecLabel,
                                    fps = fps,
                                    rttMs = rttMs,
                                    mbps = mbps,
                                    decodeMs = decMs,
                                ),
                            ),
                        )
                    }
                }
            }
        }
    }

    private fun handleEvent(
        kind: Int,
        a: Int,
        b: Int,
        c: Int,
        d: Int,
        e: Int,
        data: ByteArray?,
        epoch: Long,
    ) {
        when (kind) {
            UulanNative.EV_CURSOR_SHAPE -> {
                if (data == null || d <= 0 || e <= 0 || data.size < d * e * 4) return
                val pixels = IntArray(d * e)
                var idx = 0
                for (i in pixels.indices) {
                    val blue = data[idx].toInt() and 0xFF
                    val green = data[idx + 1].toInt() and 0xFF
                    val red = data[idx + 2].toInt() and 0xFF
                    val alpha = data[idx + 3].toInt() and 0xFF
                    pixels[i] = (alpha shl 24) or (red shl 16) or (green shl 8) or blue
                    idx += 4
                }
                val bmp = Bitmap.createBitmap(pixels, d, e, Bitmap.Config.ARGB_8888)
                val cur = RemoteCursor(id = a, hotX = b, hotY = c, bitmap = bmp)
                cursorCache[a] = cur
                _cursor.value = cur
            }

            UulanNative.EV_CURSOR_SET -> {
                cursorCache[a]?.let { _cursor.value = it }
            }

            UulanNative.EV_CLIPBOARD -> {
                val text = data?.toString(Charsets.UTF_8) ?: return
                hostClipGen.incrementAndGet()
                lastRemoteClipboardText = text
                mainHandler.post {
                    runCatching {
                        clipboardManager?.setPrimaryClip(ClipData.newPlainText("uulan", text))
                    }
                }
            }

            UulanNative.EV_PRIVACY -> {
                val on = a == UulanNative.PRIVACY_ON
                val dark = a == UulanNative.PRIVACY_DISPLAYS_OFF
                val supported = a != UulanNative.PRIVACY_UNSUPPORTED
                val h = handleRef.get()
                val superScreen = if (h != 0L) UulanNative.netSuperScreenCurrent(h) else -1
                _state.update { s ->
                    val sess = s.session ?: return@update s
                    s.copy(
                        session = sess.copy(
                            privacyOn = on,
                            displaysOff = dark,
                            privacySupported = supported,
                            superScreen = superScreen,
                        ),
                    )
                }
                // The note comes from the shared Rust code (it also falls back for older hosts).
                val msg = data?.toString(Charsets.UTF_8).orEmpty()
                if (msg.isNotEmpty()) showNotice(msg)
            }

            UulanNative.EV_STREAM_SIZE -> {
                if (a > 0 && b > 0) {
                    _state.update { s ->
                        val sess = s.session ?: return@update s
                        s.copy(session = sess.copy(streamWidth = a, streamHeight = b))
                    }
                }
            }

            UulanNative.EV_CLIPBOARD_FILES -> {
                val json = data?.toString(Charsets.UTF_8) ?: return
                runCatching { JSONObject(json) }.getOrNull()?.let { onHostCopied(it) }
            }

            UulanNative.EV_NOTICE -> {
                val msg = data?.toString(Charsets.UTF_8)?.takeIf { it.isNotBlank() } ?: return
                showNotice(msg)
            }

            UulanNative.EV_TRANSFER -> {
                val json = data?.toString(Charsets.UTF_8) ?: "[]"
                val items = TransferItem.listFromJson(json)
                if (items.isEmpty()) {
                    cleanStagedSendFiles()
                }
                _state.update { s ->
                    val sess = s.session ?: return@update s
                    s.copy(session = sess.copy(transfers = items))
                }
                val activeDetail = items.firstOrNull()?.let { "${it.title} ${it.detail}" }.orEmpty()
                mainHandler.post {
                    FileTransferService.update(appContext, items.isNotEmpty(), activeDetail)
                }
            }

            UulanNative.EV_CHROMA -> {
                val chroma444 = a != 0
                _state.update { s ->
                    val sess = s.session ?: return@update s
                    val nextInfo = sess.info.copy(chroma444 = chroma444)
                    s.copy(
                        session = sess.copy(
                            info = nextInfo,
                            stats = sess.stats.copy(codecLabel = nextInfo.codecLabel),
                        ),
                    )
                }
                if (!chroma444) {
                    showNotice("对方已从 4:4:4 降级为 4:2:0")
                }
            }

            UulanNative.EV_SECOND_SCREEN -> {
                val words = SecondScreenWords.fromJson(data?.toString(Charsets.UTF_8).orEmpty()) ?: return
                _state.update { s ->
                    val sess = s.session ?: return@update s
                    s.copy(session = sess.copy(secondScreen = sess.secondScreen?.copy(side = a, words = words)))
                }
            }

            UulanNative.EV_CLOSED -> {
                if (intentionalClose || closingEpoch != epoch) return
                val reason = data?.toString(Charsets.UTF_8)?.takeIf { it.isNotBlank() } ?: "连接已断开"
                val retryRecommended = (a and UulanNative.CLOSE_RETRY_RECOMMENDED) != 0
                val byHostBye = (a and UulanNative.CLOSE_BY_HOST_BYE) != 0
                if (retryRecommended && !byHostBye) {
                    if (!appInForeground) {
                        pendingAutoReconnectReason = reason
                        return
                    }
                    tryAutoReconnect(reason)
                    return
                }
                disconnect(reason)
            }
        }
    }

    private fun tryAutoReconnect(reason: String) {
        val current = _state.value.session ?: return
        if (current.reconnecting) return
        val now = SystemClock.elapsedRealtime()
        if (lastAutoReconnectAtMs != 0L && now - lastAutoReconnectAtMs < 10_000L) {
            disconnect("连接已断开：$reason")
            return
        }
        lastAutoReconnectAtMs = now
        val rcEpoch = ++reconnectEpoch
        _state.update { s ->
            val sess = s.session ?: return@update s
            s.copy(session = sess.copy(reconnecting = true, notice = "连接中断，正在重连…（$reason）"))
        }

        scope.launch {
            intentionalClose = true
            val resume = teardownMediaAndNet(comingBack = true)
            if (reconnectEpoch != rcEpoch) return@launch
            val hevcAvail = _state.value.codecSummary?.hevcAvailable ?: DeviceCodecs.hasHardwareHevc()
            var lastErr = "连接失败"
            for (attempt in 0 until 3) {
                if (attempt > 0) delay(1000L)
                if (reconnectEpoch != rcEpoch) return@launch
                val res = openConnection(
                    host = current.host,
                    port = current.port,
                    password = current.password,
                    displayId = current.info.displayId,
                    nativeWidth = current.nativeWidth,
                    nativeHeight = current.nativeHeight,
                    settings = current.settings,
                    hevcAvailable = hevcAvail,
                    viewportW = viewportWidth,
                    viewportH = viewportHeight,
                    cursorInVideoOverride = current.settings.cursorInVideo || current.gameMode,
                    resume = resume,
                    secondScreen = current.secondScreen,
                )
                val pair = res.getOrNull()
                if (pair != null) {
                    val (newHandle, newInfo) = pair
                    if (reconnectEpoch != rcEpoch) {
                        runCatching { UulanNative.netClose(newHandle) }
                        runCatching { UulanNative.netFree(newHandle) }
                        return@launch
                    }
                    val combos = loadCombos(newInfo.hostOs)
                    installSession(
                        handle = newHandle,
                        info = newInfo,
                        host = current.host,
                        port = current.port,
                        password = current.password,
                        nativeWidth = current.nativeWidth,
                        nativeHeight = current.nativeHeight,
                        settings = current.settings,
                        combos = combos,
                        gameMode = current.gameMode,
                        secondScreen = current.secondScreen,
                    )
                    showNotice("已重新连接")
                    return@launch
                }
                lastErr = res.exceptionOrNull()?.message ?: "重连失败"
                if (lastErr.contains("密码") || lastErr.contains("版本")) break
            }
            if (reconnectEpoch == rcEpoch) {
                disconnect("连接已断开：$reason\n重连失败：$lastErr")
            }
        }
    }

    fun showNotice(message: String) {
        _state.update { s ->
            val sess = s.session ?: return@update s
            s.copy(session = sess.copy(notice = message))
        }
        noticeJob?.cancel()
        noticeJob = scope.launch {
            delay(3000)
            _state.update { s ->
                val sess = s.session ?: return@update s
                if (sess.notice == message) s.copy(session = sess.copy(notice = null)) else s
            }
        }
    }

    fun reconnectWith(
        newSettings: StreamSettings? = null,
        newDisplayId: Int? = null,
        newGameMode: Boolean? = null,
        newPortrait: Boolean? = null,
        pendingNotice: String = "正在应用新设置…",
        doneNotice: String = "已应用新设置",
    ) {
        val current = _state.value.session ?: return
        if (current.reconnecting) return
        val prevSettings = current.settings
        val prevDisplayId = current.info.displayId
        val prevGameMode = current.gameMode
        val targetSettings = sanitizeSettings(newSettings ?: prevSettings)
        val targetDisplayId = newDisplayId ?: prevDisplayId
        val targetGameMode = newGameMode ?: prevGameMode
        val targetScreen = current.secondScreen?.let { it.copy(portrait = newPortrait ?: it.portrait) }
        val rcEpoch = ++reconnectEpoch

        _state.update { s ->
            val sess = s.session ?: return@update s
            s.copy(session = sess.copy(reconnecting = true, notice = pendingNotice))
        }

        scope.launch {
            intentionalClose = true
            val resume = teardownMediaAndNet(comingBack = true)
            if (reconnectEpoch != rcEpoch) return@launch
            val hevcAvail = _state.value.codecSummary?.hevcAvailable ?: DeviceCodecs.hasHardwareHevc()
            val res = openConnection(
                host = current.host,
                port = current.port,
                password = current.password,
                displayId = targetDisplayId,
                nativeWidth = current.nativeWidth,
                nativeHeight = current.nativeHeight,
                settings = targetSettings,
                hevcAvailable = hevcAvail,
                viewportW = viewportWidth,
                viewportH = viewportHeight,
                cursorInVideoOverride = targetSettings.cursorInVideo || targetGameMode,
                resume = resume,
                secondScreen = targetScreen,
            )
            res.fold(
                onSuccess = { (newHandle, newInfo) ->
                    if (reconnectEpoch != rcEpoch) {
                        runCatching { UulanNative.netClose(newHandle) }
                        runCatching { UulanNative.netFree(newHandle) }
                        return@launch
                    }
                    val combos = loadCombos(newInfo.hostOs)
                    val updatedHosts = updateSavedHosts(
                        existing = _state.value.config.hosts,
                        host = current.host,
                        port = current.port,
                        name = newInfo.hostName,
                        password = savedPasswordFor(current.host, current.port),
                        displayId = if (targetScreen != null) savedDisplayFor(current.host, current.port) else newInfo.displayId,
                        os = newInfo.hostOs,
                    )
                    saveConfig(_state.value.config.copy(settings = targetSettings, hosts = updatedHosts))
                    installSession(
                        handle = newHandle,
                        info = newInfo,
                        host = current.host,
                        port = current.port,
                        password = current.password,
                        nativeWidth = current.nativeWidth,
                        nativeHeight = current.nativeHeight,
                        settings = targetSettings,
                        combos = combos,
                        gameMode = targetGameMode,
                        secondScreen = targetScreen,
                    )
                    if (targetScreen != null) updateMobilePrefs { it.used("${current.host}:${current.port}", targetScreen) }
                    showNotice(doneNotice)
                },
                onFailure = {
                    if (reconnectEpoch != rcEpoch) return@launch
                    // Automatic rollback to last working parameters.
                    val rollback = openConnection(
                        host = current.host,
                        port = current.port,
                        password = current.password,
                        displayId = prevDisplayId,
                        nativeWidth = current.nativeWidth,
                        nativeHeight = current.nativeHeight,
                        settings = prevSettings,
                        hevcAvailable = hevcAvail,
                        viewportW = viewportWidth,
                        viewportH = viewportHeight,
                        cursorInVideoOverride = prevSettings.cursorInVideo || prevGameMode,
                        resume = resume,
                        secondScreen = current.secondScreen,
                    )
                    rollback.fold(
                        onSuccess = { (rbHandle, rbInfo) ->
                            if (reconnectEpoch != rcEpoch) {
                                runCatching { UulanNative.netClose(rbHandle) }
                                runCatching { UulanNative.netFree(rbHandle) }
                                return@launch
                            }
                            val combos = loadCombos(rbInfo.hostOs)
                            installSession(
                                handle = rbHandle,
                                info = rbInfo,
                                host = current.host,
                                port = current.port,
                                password = current.password,
                                nativeWidth = current.nativeWidth,
                                nativeHeight = current.nativeHeight,
                                settings = prevSettings,
                                combos = combos,
                                gameMode = prevGameMode,
                                secondScreen = current.secondScreen,
                            )
                            showNotice("新设置无法生效，已恢复原设置")
                        },
                        onFailure = { err ->
                            if (reconnectEpoch == rcEpoch) {
                                disconnect(err.message ?: "重连失败")
                            }
                        },
                    )
                },
            )
        }
    }

    /** A swipe along the quick rail: the host's next display, or the one before. */
    fun switchDisplayBySwipe(along: Float) {
        val sess = _state.value.session ?: return
        if (sess.reconnecting) return
        val displays = sess.info.displays
        val now = displays.indexOfFirst { it.id == sess.info.displayId }.coerceAtLeast(0)
        val next = DisplaySwitcher.nextDisplayIndex(now, displays.size, along, 0f) ?: return
        val label = displays[next].displayLabel(next)
        reconnectWith(
            newDisplayId = displays[next].id,
            pendingNotice = "正在切换到 $label…",
            doneNotice = "已切换到 $label",
        )
    }

    fun disconnect(errorReason: String? = null) {
        reconnectEpoch++
        pendingAutoReconnectReason = null
        lastAutoReconnectAtMs = 0L
        intentionalClose = true
        // Ended here, not broken off: the computer needn't keep the display for a reconnect.
        if (errorReason == null && _state.value.session?.secondScreen != null) {
            handleRef.get().takeIf { it != 0L }?.let { UulanNative.netEndSecondScreen(it) }
        }
        teardownMediaAndNet()
        viewZoom = 1f
        requestPictureSize(null)
        _state.update {
            it.copy(
                session = null,
                connecting = false,
                connectError = errorReason,
            )
        }
        mainHandler.post {
            wifiLatency.hold(false)
            SessionService.stop(appContext)
            FileTransferService.update(appContext, false)
        }
    }

    /** [comingBack]: for a reconnect, which goes on with what this returns (UulanNative.netLeave). */
    private fun teardownMediaAndNet(comingBack: Boolean = false): String? {
        var resume: String? = null
        statsJob?.cancel()
        statsJob = null
        val h = handleRef.getAndSet(0L)
        val vid = activeViewerId
        activeViewerId = 0L
        fileConnected = false
        audioPlayer?.stop()
        audioPlayer = null
        videoDecoder?.stop()
        videoDecoder = null
        if (vid != 0L) {
            runCatching { UulanNative.viewerFileClose(vid) }
        }
        if (h != 0L) {
            if (comingBack) resume = runCatching { UulanNative.netLeave(h) }.getOrNull()
            runCatching { UulanNative.netClose(h) }
            runCatching { UulanNative.netFree(h) }
        }
        cleanStagedSendFiles()
        return resume
    }

    // ---- Foreground / visibility / viewport ----

    fun onAppForeground(foreground: Boolean) {
        appInForeground = foreground
        if (foreground) {
            val pendingReason = pendingAutoReconnectReason
            if (pendingReason != null) {
                pendingAutoReconnectReason = null
                if (_state.value.session != null) {
                    tryAutoReconnect(pendingReason)
                    wifiLatency.hold(true)
                    checkUpdates()
                    return
                }
            }
        }
        val h = handleRef.get()
        if (h != 0L) {
            UulanNative.netVisible(h, foreground)
            if (foreground) {
                UulanNative.netRequestKeyframe(h, false)
                syncLocalClipboardIfChanged()
            } else {
                UulanNative.netReleaseAll(h)
            }
        }
        wifiLatency.hold(foreground && h != 0L)
        if (foreground) checkUpdates()
    }

    /** The window before there is a session: what its first picture is asked for at, sideways as the
     *  session will start. */
    fun windowSized(w: Int, h: Int) {
        if (_state.value.session == null) showPictureAt(maxOf(w, h), minOf(w, h), 1f)
    }

    /** The picture is shown in a view of [w] x [h] pixels at this zoom. */
    fun showPictureAt(w: Int, h: Int, zoom: Float) {
        if (w <= 0 || h <= 0) return
        viewSize = w to h
        viewZoom = zoom
        requestPictureSize(_state.value.session?.info)
    }

    private fun requestPictureSize(info: SessionInfo?) {
        // A second screen streams its whole monitor, whatever way the phone is being turned.
        if (_state.value.session?.secondScreen != null) return
        val (w, h) = viewSize
        val display = info?.displays?.find { it.id == info.displayId }
        val mime = if (info?.hevc == true) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val (pw, ph) = PictureRequest.size(w, h, viewZoom, display?.width ?: 0, display?.height ?: 0) { sw, sh ->
            DeviceCodecs.decodesInTime(mime, sw, sh, info?.fps ?: 60)
        }
        if (pw <= 0 || ph <= 0 || (pw == viewportWidth && ph == viewportHeight)) return
        viewportWidth = pw
        viewportHeight = ph
        val handle = handleRef.get()
        if (handle != 0L) UulanNative.netViewport(handle, pw, ph)
    }

    // ---- 副屏: this phone is the computer's second screen ----

    val secondScreenLabels: SecondScreenLabels by lazy { SecondScreenLabels.fromJson(UulanNative.secondScreenLabels()) }

    /** Whether touches, a mouse and a keyboard here work the computer (remembered). */
    fun setScreenInput(on: Boolean) {
        val sess = _state.value.session ?: return
        val h = handleRef.get()
        if (h == 0L || sess.secondScreen == null) return
        UulanNative.netSetInput(h, on)
        updateSettings { it.copy(secondScreenInput = on) }
        _state.update { s ->
            val cur = s.session ?: return@update s
            s.copy(session = cur.copy(settings = cur.settings.copy(secondScreenInput = on)))
        }
    }

    fun moveSecondScreen(side: Int) {
        val h = handleRef.get()
        if (h != 0L) UulanNative.netMoveSecondScreen(h, side)
    }

    // ---- Input helpers ----

    /** Where the user's own input goes: nowhere (0) while only watching. */
    private fun inputHandle(): Long = if (_state.value.session?.viewOnly == true) 0L else handleRef.get()

    fun toggleViewOnly() {
        val sess = _state.value.session ?: return
        val next = !sess.viewOnly
        if (next) releaseAllInput()
        _state.update { s ->
            val cur = s.session ?: return@update s
            s.copy(session = cur.copy(viewOnly = next))
        }
        showNotice(if (next) "仅观看：不会操作对方电脑" else "已恢复操作")
    }

    fun sendKey(scancode: Int, down: Boolean) {
        val h = inputHandle()
        if (h != 0L) UulanNative.netKey(h, scancode, down)
    }

    fun sendCombo(scancodes: List<Int>) {
        val h = inputHandle()
        if (h == 0L) return
        for (code in scancodes) UulanNative.netKey(h, code, true)
        for (code in scancodes.reversed()) UulanNative.netKey(h, code, false)
    }

    fun sendText(text: String) {
        val h = inputHandle()
        if (h == 0L || text.isEmpty()) return
        if (text.all { Keys.forChar(it) != null }) {
            for (ch in text) {
                val (code, shift) = Keys.forChar(ch) ?: continue
                if (shift) UulanNative.netKey(h, Keys.SHIFT, true)
                UulanNative.netKey(h, code, true)
                UulanNative.netKey(h, code, false)
                if (shift) UulanNative.netKey(h, Keys.SHIFT, false)
            }
            return
        }
        val sess = _state.value.session ?: return
        if (!sess.settings.clipboard || !sess.info.clipboard) {
            showNotice("请先开启剪贴板同步以输入中文/符号")
            return
        }
        lastRemoteClipboardText = text
        UulanNative.netClipboard(h, text)
        val pasteMod = if (sess.info.hostOs == UulanNative.OS_MAC) Keys.WIN else Keys.CTRL
        UulanNative.netKey(h, pasteMod, true)
        UulanNative.netKey(h, 0x2F, true) // V
        UulanNative.netKey(h, 0x2F, false)
        UulanNative.netKey(h, pasteMod, false)
    }

    fun sendMouseMove(xU16: Int, yU16: Int) {
        val h = inputHandle()
        if (h != 0L) UulanNative.netMouseMove(h, xU16.coerceIn(0, 65535), yU16.coerceIn(0, 65535))
    }

    fun sendMouseRelative(dx: Int, dy: Int) {
        val h = inputHandle()
        if (h != 0L && (dx != 0 || dy != 0)) UulanNative.netMouseRelative(h, dx, dy)
    }

    fun sendMouseButton(button: Int, down: Boolean, xU16: Int, yU16: Int, here: Boolean = false) {
        val h = inputHandle()
        if (h != 0L) {
            UulanNative.netMouseButton(
                h,
                button,
                down,
                xU16.coerceIn(0, 65535),
                yU16.coerceIn(0, 65535),
                here,
            )
        }
    }

    /** 1/120 notch units. [precise]: continuous scrolling (a finger drag, a touchpad), which the
     *  host passes on without smoothing it again; false for whole mouse-wheel notches. */
    fun sendScroll(dx: Int, dy: Int, precise: Boolean) {
        val h = inputHandle()
        if (h != 0L && (dx != 0 || dy != 0)) UulanNative.netScroll(h, dx, dy, precise)
    }

    fun releaseAllInput() {
        val h = handleRef.get()
        if (h != 0L) UulanNative.netReleaseAll(h)
    }

    fun requestKeyframe(throttled: Boolean = false) {
        val h = handleRef.get()
        if (h != 0L) UulanNative.netRequestKeyframe(h, throttled)
    }

    fun togglePrivacy() {
        val sess = _state.value.session ?: return
        val h = handleRef.get()
        if (h == 0L) return
        showNotice(if (sess.privacyOn) "正在关闭隐私屏…" else "正在开启隐私屏…")
        UulanNative.netPrivacyMode(h, if (sess.privacyOn) UulanNative.PRIVACY_MODE_OFF else UulanNative.PRIVACY_MODE_COVER)
    }

    /** 熄屏: the host's displays go dark (or come back). */
    fun toggleDisplaysOff() {
        val sess = _state.value.session ?: return
        val h = handleRef.get()
        if (h == 0L) return
        showNotice(if (sess.displaysOff) "正在恢复对方的显示器…" else "正在关闭对方的显示器（熄屏要几秒）…")
        UulanNative.netPrivacyMode(h, if (sess.displaysOff) UulanNative.PRIVACY_MODE_OFF else UulanNative.PRIVACY_MODE_DISPLAYS_OFF)
    }

    /** 超级屏's sizes for this host, from the shared Rust list: index there and label (the first: this phone's own screen). */
    fun superScreens(hostOs: Int): List<IndexedValue<String>> = superScreensByOs.getOrPut(hostOs) {
        runCatching {
            val arr = org.json.JSONArray(UulanNative.superScreens(hostOs))
            List(arr.length()) { arr.getJSONObject(it).run { IndexedValue(getInt("index"), optString("label")) } }
        }.getOrDefault(emptyList())
    }
    private val superScreensByOs = mutableMapOf<Int, List<IndexedValue<String>>>()

    /** 超级屏: the host's displays dark, with a virtual monitor of size [index] (again: off). */
    fun pickSuperScreen(index: Int) {
        val h = handleRef.get()
        if (h == 0L) return
        val note = UulanNative.netSuperScreen(h, index)
        if (note.isNotEmpty()) showNotice(note)
    }

    /** Saves a picture picked on Android as the viewer's privacy-screen image and pushes it to the host. */
    fun setPrivacyImageFromUri(uri: Uri) {
        scope.launch {
            val jpeg = runCatching {
                // As sRGB: a photo is often in Display P3, and a Windows host doesn't look at the
                // profile that says so.
                val srgb = BitmapFactory.Options().apply { inPreferredColorSpace = ColorSpace.get(ColorSpace.Named.SRGB) }
                val bmp = appContext.contentResolver.openInputStream(uri)?.use { BitmapFactory.decodeStream(it, null, srgb) }
                    ?: return@runCatching null
                val maxSide = 3840
                val scaled = if (bmp.width > maxSide || bmp.height > maxSide) {
                    val k = maxSide.toFloat() / maxOf(bmp.width, bmp.height).toFloat()
                    val nw = (bmp.width * k).toInt().coerceAtLeast(1)
                    val nh = (bmp.height * k).toInt().coerceAtLeast(1)
                    Bitmap.createScaledBitmap(bmp, nw, nh, true).also {
                        if (it !== bmp) bmp.recycle()
                    }
                } else {
                    bmp
                }
                val out = java.io.ByteArrayOutputStream()
                scaled.compress(Bitmap.CompressFormat.JPEG, 90, out)
                scaled.recycle()
                out.toByteArray()
            }.getOrNull()
            if (jpeg == null || jpeg.isEmpty()) {
                val msg = "读取图片失败，请选择其他图片"
                _state.update { it.copy(privacyImageMessage = msg) }
                showNotice(msg)
                return@launch
            }
            val err = runCatching { UulanNative.setPrivacyImage(jpeg) }.getOrElse { "保存图片失败" }
            if (err != null) {
                _state.update { it.copy(privacyImageMessage = err) }
                showNotice(err)
                return@launch
            }
            _state.update { it.copy(hasPrivacyImage = true, privacyImageMessage = null) }
            val h = handleRef.get()
            if (h != 0L) UulanNative.netSyncPrivacyImage(h)
            showNotice("隐私屏图片已更新（开启隐私屏时将在对方电脑显示）")
        }
    }

    /** Clears the viewer's privacy-screen picture (back to black) and syncs to the host. */
    fun clearPrivacyImage() {
        scope.launch {
            val err = runCatching { UulanNative.setPrivacyImage(null) }.getOrElse { "清除图片失败" }
            if (err != null) {
                _state.update { it.copy(privacyImageMessage = err) }
                showNotice(err)
                return@launch
            }
            _state.update { it.copy(hasPrivacyImage = false, privacyImageMessage = null) }
            val h = handleRef.get()
            if (h != 0L) UulanNative.netSyncPrivacyImage(h)
            showNotice("隐私屏已恢复为黑屏")
        }
    }

    fun toggleGameMode() {
        val sess = _state.value.session ?: return
        val next = !sess.gameMode
        if (!sess.settings.cursorInVideo) {
            reconnectWith(
                newGameMode = next,
                pendingNotice = if (next) "正在开启游戏模式…" else "正在关闭游戏模式…",
                doneNotice = if (next) "已开启游戏模式" else "已关闭游戏模式",
            )
        } else {
            _state.update { s ->
                val cur = s.session ?: return@update s
                s.copy(session = cur.copy(gameMode = next))
            }
            showNotice(if (next) "已开启游戏模式" else "已关闭游戏模式")
        }
    }

    fun toggleShowStats() {
        val next = !_state.value.config.settings.showStats
        updateSettings { it.copy(showStats = next) }
        _state.update { s ->
            val sess = s.session ?: return@update s
            s.copy(session = sess.copy(settings = sess.settings.copy(showStats = next)))
        }
    }

    fun toggleSwapCtrlCmd() {
        val next = !_state.value.config.settings.swapCtrlCmd
        updateSettings { it.copy(swapCtrlCmd = next) }
        _state.update { s ->
            val sess = s.session ?: return@update s
            s.copy(session = sess.copy(settings = sess.settings.copy(swapCtrlCmd = next)))
        }
    }

    // ---- Clipboard & File Transfer ----

    fun syncLocalClipboardIfChanged() {
        val h = handleRef.get()
        val sess = _state.value.session ?: return
        if (h == 0L || !sess.info.clipboard) return
        mainHandler.post {
            val clip = clipboardManager?.primaryClip ?: return@post
            if (clip.itemCount == 0) return@post
            val item = clip.getItemAt(0)
            val desc = clip.description
            val image = item.uri != null && item.text.isNullOrEmpty() &&
                (0 until desc.mimeTypeCount).any { desc.getMimeType(it).startsWith("image/") }
            if (image) {
                val uri = item.uri
                if (uri == lastClipImageUri || !sess.info.fileClipBidir) return@post
                lastClipImageUri = uri
                lastRemoteClipboardText = null
                scope.launch { sendLocalImage(uri) }
                return@post
            }
            val text = item.coerceToText(appContext)?.toString() ?: return@post
            if (text.isNotEmpty() && text != lastRemoteClipboardText) {
                lastRemoteClipboardText = text
                scope.launch {
                    val cur = handleRef.get()
                    if (cur != 0L) UulanNative.netClipboard(cur, text)
                }
            }
        }
    }

    fun sendClipboardText(text: String) {
        val h = handleRef.get()
        if (h == 0L || text.isEmpty()) return
        lastRemoteClipboardText = text
        scope.launch {
            UulanNative.netClipboard(h, text)
            showNotice("已发送剪贴板文本")
        }
    }

    fun pullRemoteClipboardFiles(quiet: Boolean = false) {
        val h = handleRef.get()
        if (h == 0L) return
        scope.launch {
            if (!ensureFileConnection()) return@launch
            UulanNative.netFilePull(h)
            if (!quiet) showNotice("正在接收对方复制的文件…")
        }
    }

    /** A picture copied on this phone: kept for the host as PNG and announced, so it pastes there. */
    private fun sendLocalImage(uri: Uri) {
        val bytes = runCatching { appContext.contentResolver.openInputStream(uri)?.use { it.readBytes() } }.getOrNull() ?: return
        val isPng = bytes.size > 8 && bytes[0] == 0x89.toByte() && bytes[1] == 'P'.code.toByte()
        val png = if (isPng) bytes else {
            val bmp = BitmapFactory.decodeByteArray(bytes, 0, bytes.size) ?: return
            java.io.ByteArrayOutputStream().also { bmp.compress(Bitmap.CompressFormat.PNG, 100, it) }.toByteArray()
        }
        if (!ensureFileConnection()) return
        val (vid, h) = activeViewerId to handleRef.get()
        if (vid == 0L || h == 0L) return
        UulanNative.viewerClearFiles(vid)
        val json = UulanNative.viewerOfferImage(vid, png)
        if (json != null) {
            UulanNative.netClipboardFiles(h, json)
        } else {
            UulanNative.netWithdrawClipboardFiles(h)
            showNotice("图片太大，没有同步到对方")
        }
    }

    /**
     * Something was copied on the host (files or a picture; no items: withdrawn). A picture is
     * fetched and put on this phone's clipboard; files not too big are received right away.
     */
    private fun onHostCopied(o: JSONObject) {
        val gen = hostClipGen.incrementAndGet()
        val tops = o.optJSONArray("tops") ?: return
        val id = o.optLong("id", 0L).toInt()
        if (tops.length() == 0 || id == 0) return
        val label = o.optString("label", "")
        if (o.optBoolean("image", false)) {
            scope.launch {
                if (!ensureFileConnection()) return@launch
                val r = runCatching { JSONObject(UulanNative.filesFetch(activeViewerId, id)) }.getOrNull() ?: return@launch
                val path = r.optJSONArray("paths")?.optString(0)?.takeIf { it.isNotEmpty() } ?: return@launch
                val src = java.io.File(path)
                val dir = java.io.File(appContext.cacheDir, "clip").apply { mkdirs() }
                dir.listFiles()?.forEach { it.delete() }
                val dst = java.io.File(dir, "uulan-${System.currentTimeMillis()}.png")
                if (!src.renameTo(dst)) {
                    runCatching { src.copyTo(dst, overwrite = true) }
                    src.delete()
                }
                src.parentFile?.delete()
                val uri = runCatching {
                    androidx.core.content.FileProvider.getUriForFile(appContext, "${appContext.packageName}.clip", dst)
                }.getOrNull() ?: return@launch
                mainHandler.post {
                    if (gen != hostClipGen.get()) return@post
                    lastClipImageUri = uri
                    runCatching {
                        clipboardManager?.setPrimaryClip(ClipData.newUri(appContext.contentResolver, "uulan", uri))
                        showNotice("已复制对方的图片，可直接粘贴")
                    }
                }
            }
            return
        }
        val total = if (o.isNull("total")) -1L else o.optLong("total", -1L)
        if (total in 0..AUTO_RECEIVE_LIMIT) {
            pullRemoteClipboardFiles(quiet = true)
            showNotice("正在接收对方复制的$label…")
        } else {
            showNotice("对方复制了$label（较大），可在「文件 › 接收对方复制的文件」中接收")
        }
    }

    private fun ensureFileConnection(): Boolean {
        val sess = _state.value.session ?: return false
        val vid = activeViewerId
        if (vid == 0L) return false
        if (fileConnected) return true
        val err = UulanNative.viewerFileConnect(vid, sess.host, sess.port, sess.info.token)
        return if (err == null) {
            fileConnected = true
            true
        } else {
            showNotice(err)
            false
        }
    }

    suspend fun listRemoteDir(path: String, showHidden: Boolean = false): RemoteDirListing {
        val vid = activeViewerId
        if (vid == 0L) return RemoteDirListing(error = "会话未连接")
        if (!ensureFileConnection()) return RemoteDirListing(error = "无法建立文件连接")
        val raw = UulanNative.filesListDir(vid, path, showHidden)
        return RemoteFileEntryListing.parse(raw)
    }

    fun downloadRemoteFiles(paths: List<String>) {
        if (paths.isEmpty()) return
        scope.launch {
            if (!ensureFileConnection()) return@launch
            val vid = activeViewerId
            val arr = JSONArray().apply { paths.forEach { put(it) } }.toString()
            if (UulanNative.filesDownload(vid, arr)) {
                showNotice("已开始下载到 ${downloadFolderLabel()}")
            } else {
                showNotice("下载请求失败")
            }
        }
    }

    fun sendUris(uris: List<Uri>) {
        if (uris.isEmpty()) return
        scope.launch {
            if (!ensureFileConnection()) return@launch
            showNotice(if (uris.size == 1) "正在准备发送文件…" else "正在准备发送 ${uris.size} 个文件…")
            val stageRoot = File(appContext.cacheDir, "uulan-send/${UUID.randomUUID()}").apply { mkdirs() }
            val stagedPaths = ArrayList<String>()
            uris.forEachIndexed { idx, uri ->
                val name = resolveDisplayName(uri)?.takeIf { it.isNotBlank() } ?: "file_$idx"
                val subDir = File(stageRoot, idx.toString()).apply { mkdirs() }
                val target = File(subDir, name)
                val ok = runCatching {
                    appContext.contentResolver.openInputStream(uri)?.use { input ->
                        target.outputStream().use { output -> input.copyTo(output) }
                    }
                }.isSuccess
                if (ok && target.exists()) {
                    stagedPaths.add(target.absolutePath)
                }
            }
            if (stagedPaths.isEmpty()) {
                stageRoot.deleteRecursively()
                showNotice("无法读取所选文件")
                return@launch
            }
            val arr = JSONArray().apply { stagedPaths.forEach { put(it) } }.toString()
            if (UulanNative.filesSend(activeViewerId, arr)) {
                showNotice("正在发送 ${stagedPaths.size} 个文件…")
            } else {
                stageRoot.deleteRecursively()
                showNotice("发送文件失败")
            }
        }
    }

    fun cancelTransfer(dir: String) {
        val vid = activeViewerId
        if (vid != 0L) {
            scope.launch {
                if (dir == "recv") {
                    UulanNative.filesCancelRecv(vid)
                } else {
                    UulanNative.filesCancelSend(vid)
                }
            }
        }
    }

    fun cancelAllTransfers() {
        val vid = activeViewerId
        if (vid != 0L) {
            scope.launch {
                UulanNative.filesCancelAll(vid)
            }
        }
    }

    fun downloadDirPath(): String = downloadDir.absolutePath

    fun downloadFolderLabel(): String {
        val public = File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "uulan")
        return if (downloadDir.absolutePath == public.absolutePath) {
            "Download/uulan"
        } else {
            "应用下载目录（路径见「关于」页）"
        }
    }

    private fun cleanStagedSendFiles() {
        runCatching {
            File(appContext.cacheDir, "uulan-send").takeIf { it.exists() }?.deleteRecursively()
        }
    }

    private fun resolveDisplayName(uri: Uri): String? {
        runCatching {
            appContext.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                if (c.moveToFirst()) {
                    val idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (idx >= 0) return c.getString(idx)?.replace('/', '_')
                }
            }
        }
        return uri.lastPathSegment?.substringAfterLast('/')?.replace('/', '_')
    }

    private fun loadCombos(hostOs: Int): List<RemoteCombo> {
        val raw = runCatching { UulanNative.combos(hostOs) }.getOrNull()
        val parsed = if (!raw.isNullOrBlank()) RemoteCombo.listFromJson(raw) else emptyList()
        return parsed.ifEmpty { RemoteCombo.fallbackForHostOs(hostOs) }
    }

    private fun savedDisplayFor(addr: String, port: Int): Int =
        _state.value.config.hosts.firstOrNull { it.addr == addr && it.port == port }?.displayId ?: 0

    private fun updateSavedHosts(
        existing: List<SavedHost>,
        host: String,
        port: Int,
        name: String,
        password: String,
        displayId: Int,
        os: Int,
    ): List<SavedHost> {
        val nowSec = System.currentTimeMillis() / 1000L
        val entry = SavedHost(
            addr = host,
            port = port,
            name = name,
            password = password,
            displayId = displayId,
            lastUsed = nowSec,
            os = os,
        )
        return listOf(entry) + existing.filterNot { it.addr == host && it.port == port }.take(19)
    }

    companion object {
        @Volatile private var instance: SessionEngine? = null

        /** Files copied on the host up to this size are received without asking. */
        private const val AUTO_RECEIVE_LIMIT = 100L shl 20

        fun get(context: Context): SessionEngine =
            instance ?: synchronized(this) {
                instance ?: SessionEngine(context).also { instance = it }
            }
    }
}

private object RemoteFileEntryListing {
    fun parse(raw: String): RemoteDirListing = com.uulan.app.model.RemoteFileEntry.parseListing(raw)
}
