package com.uulan.app.ui

import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.uulan.app.core.ActiveSessionState
import com.uulan.app.core.MainUiState
import com.uulan.app.core.SessionEngine
import com.uulan.app.core.UulanNative
import com.uulan.app.input.DisplaySwitcher
import com.uulan.app.model.CodecPref
import com.uulan.app.model.FPS_CHOICES
import com.uulan.app.model.Quality
import com.uulan.app.model.Resolution
import com.uulan.app.model.StreamSettings
import com.uulan.app.model.ToolbarHiding
import com.uulan.app.model.TouchMode
import com.uulan.app.model.VideoTransport
import top.yukonga.miuix.kmp.basic.Text
import kotlin.math.roundToInt

/** A page of the panel. Each opens over the one before, in the same place: the panel never grows
 *  sideways over the picture. */
private enum class PanelPage(val title: String) {
    Display("显示"),
    SuperScreen("超级屏"),
    Codec("编码"),
    VideoTransport("视频传输"),
    MaxResolution("传输分辨率上限"),
    Security("安全"),
    Input("鼠标与键盘"),
    More("更多"),
    Files("文件传输"),
    Network("网络状态"),
    Toolbar("自动隐藏工具栏"),
}

/** What the panel asks of the session screen. */
class PanelActions(
    val close: () -> Unit,
    val rotate: () -> Unit,
    /** null: this phone has no small windows. */
    val smallWindow: (() -> Unit)?,
    val fillScreen: () -> Unit,
    val showWhole: () -> Unit,
    val browseFiles: () -> Unit,
)

@Composable
fun SessionPanel(
    ui: MainUiState,
    session: ActiveSessionState,
    engine: SessionEngine,
    zoomed: Boolean,
    elapsedSeconds: Long,
    actions: PanelActions,
    modifier: Modifier = Modifier,
) {
    var path by remember { mutableStateOf(emptyList<PanelPage>()) }
    val go: (PanelPage) -> Unit = { path = path + it }
    val back = { path = path.dropLast(1) }
    BackHandler(enabled = path.isNotEmpty(), onBack = back)

    val pages = PanelPages(ui, session, engine, go)
    AnimatedContent(
        targetState = path,
        transitionSpec = {
            val from = if (targetState.size > initialState.size) 1 else -1
            (slideInHorizontally(tween(200)) { it * from } + fadeIn(tween(200))) togetherWith fadeOut(tween(120))
        },
        label = "panel page",
        modifier = modifier.clipToBounds(),
    ) { shown ->
        val page = shown.lastOrNull()
        Column(Modifier.fillMaxSize()) {
            if (page == null) StatusLine(session) { go(PanelPage.Security) } else PanelHeader(page.title, back)
            Column(
                Modifier
                    .weight(1f)
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState())
                    .padding(bottom = 14.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                if (page == null) Tiles(session, engine, zoomed, actions)
                Column(Modifier.padding(horizontal = 12.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    with(pages) {
                        when (page) {
                            null -> Root()
                            PanelPage.Display -> Display()
                            PanelPage.SuperScreen -> SuperScreens()
                            PanelPage.Codec -> Codec()
                            PanelPage.VideoTransport -> VideoTransportPage()
                            PanelPage.MaxResolution -> MaxResolution()
                            PanelPage.Security -> Security()
                            PanelPage.Input -> Input()
                            PanelPage.More -> More()
                            PanelPage.Files -> Files(actions)
                            PanelPage.Network -> Network(elapsedSeconds)
                            PanelPage.Toolbar -> Toolbar()
                        }
                    }
                }
            }
        }
    }
}

/** Whether whoever is at the other computer can see what is done there, and the way to change it. */
@Composable
private fun StatusLine(session: ActiveSessionState, onClick: () -> Unit) {
    val safe = session.privacyOn || session.displaysOff
    Row(
        Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick).height(38.dp).padding(horizontal = 16.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        SessionIcon(
            if (safe) SessionIcons.ShieldOk else SessionIcons.ShieldAlert,
            if (safe) PanelStyle.Good else PanelStyle.Warning,
            17.dp,
        )
        Text(
            when {
                session.privacyOn -> "隐私屏已开启，对方屏幕看不到操作"
                session.displaysOff -> "对方屏幕已熄灭"
                else -> "对方屏幕能看到你的操作"
            },
            color = Color(0xD9FFFFFF),
            fontSize = 12.sp,
            maxLines = 1,
        )
        SessionIcon(SessionIcons.Next, Color(0x73FFFFFF), 12.dp)
    }
}

@Composable
private fun Tiles(session: ActiveSessionState, engine: SessionEngine, zoomed: Boolean, actions: PanelActions) {
    val ready = !session.reconnecting
    Row(
        Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = 12.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        PanelTile(SessionIcons.Power, "退出远控", tint = PanelStyle.Danger) {
            actions.close()
            engine.disconnect()
        }
        PanelTile(SessionIcons.Rotate, "旋转屏幕", onClick = actions.rotate)
        val audio = session.settings.audio
        PanelTile(if (audio) SessionIcons.Sound else SessionIcons.SoundOff, "声音", active = audio, enabled = ready) {
            engine.reconnectWith(newSettings = session.settings.copy(audio = !audio))
        }
        PanelTile(SessionIcons.Eye, "仅观看", active = session.viewOnly) { engine.toggleViewOnly() }
        actions.smallWindow?.let { PanelTile(SessionIcons.SmallWindow, "小窗", onClick = it) }
        if (zoomed) {
            PanelTile(SessionIcons.Shrink, "完整显示", onClick = actions.showWhole)
        } else {
            PanelTile(SessionIcons.Expand, "铺满屏幕", onClick = actions.fillScreen)
        }
        PanelTile(SessionIcons.Refresh, "刷新画面") { engine.requestKeyframe(false) }
    }
}

private class PanelPages(
    val ui: MainUiState,
    val session: ActiveSessionState,
    val engine: SessionEngine,
    val go: (PanelPage) -> Unit,
) {
    val settings = session.settings
    val info = session.info
    val prefs = ui.mobilePrefs
    val ready = !session.reconnecting

    private fun change(next: StreamSettings) {
        if (next != settings) engine.reconnectWith(newSettings = next)
    }

    @Composable
    fun Root() {
        PanelHeading("操作")
        PanelCard {
            PanelToggle("游戏模式", session.gameMode, "指针锁在对方画面里，适合转视角的游戏", ready) { engine.toggleGameMode() }
        }
        PanelCard {
            Column(Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                PanelSegments(TouchMode.entries.map { Segment(it, it.label) }, prefs.touchMode) { m ->
                    engine.updateMobilePrefs { it.copy(touchMode = m) }
                }
                PanelNote(prefs.touchMode.note, Modifier.padding(horizontal = 4.dp))
            }
            if (prefs.touchMode == TouchMode.Trackpad) {
                PanelToggle("显示鼠标按键", prefs.showMouseButtons) {
                    engine.updateMobilePrefs { it.copy(showMouseButtons = !it.showMouseButtons) }
                }
            }
        }
        PanelCard {
            for (p in listOf(PanelPage.Display, PanelPage.Security, PanelPage.Input, PanelPage.More)) {
                PanelRow(p.title) { go(p) }
            }
        }
    }

    // ---- 显示 ----

    /** For the picture as it is sent now: a phone's is far smaller than the host's screen. */
    private fun mbps(q: Quality): Int =
        (settings.copy(quality = q).bitrateKbps(session.streamWidth, session.streamHeight) / 1000.0).roundToInt()

    @Composable
    fun Display() {
        val custom = settings.quality == Quality.Custom
        PanelHeading("帧率与画质")
        PanelCard {
            Column(Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                PanelSegments(FPS_CHOICES.map { Segment(it, "${it}帧") }, settings.fps, ready) {
                    change(settings.copy(fps = it))
                }
                PanelSegments(listOf(Segment(false, "预设画质"), Segment(true, "自定义码率")), custom, ready) {
                    change(settings.copy(quality = if (it) Quality.Custom else Quality.Ultra))
                }
                if (!custom) {
                    PanelSegments(
                        Quality.entries.filter { it != Quality.Custom }.map { Segment(it, it.label, "${mbps(it)}M") },
                        settings.quality,
                        ready,
                    ) { change(settings.copy(quality = it)) }
                }
            }
            if (custom) {
                PanelSlider(
                    "码率上限", settings.customMbps.toFloat(), 2f..400f, 2f, { "${it.roundToInt()} Mbit/s" }, ready,
                ) { change(settings.copy(customMbps = it.roundToInt())) }
            }
            PanelNote(
                "用流量时最多约 ${(mbps(settings.quality) * 60 / 8.0).roundToInt()} MB/分钟，画面不动时少得多",
                Modifier.padding(start = 14.dp, end = 14.dp, bottom = 10.dp),
            )
        }

        val superScreens = info.can(UulanNative.CAP_SUPER_SCREEN) && engine.superScreens(info.hostOs).isNotEmpty()
        if (info.displays.isNotEmpty()) {
            PanelHeading("多显示屏管理")
            PanelCard {
                info.displays.forEachIndexed { i, d ->
                    PanelChoice(
                        d.displayLabel(i),
                        chosen = d.id == info.displayId,
                        detail = "${d.width}×${d.height}${if (d.main) " · 主屏" else ""}",
                        enabled = ready,
                    ) { if (d.id != info.displayId) engine.reconnectWith(newDisplayId = d.id) }
                }
                if (superScreens) {
                    PanelRow("超级屏", if (session.superScreen >= 0) "已开启" else "关闭") { go(PanelPage.SuperScreen) }
                }
            }
        }

        val decodes444 = ui.codecSummary?.hevc444Available == true
        val can444 = decodes444 && settings.codec != CodecPref.H264
        PanelHeading("画面")
        PanelCard {
            PanelRow("传输分辨率上限", settings.maxResolution.label.substringBefore('（')) { go(PanelPage.MaxResolution) }
            PanelRow("编码", settings.codec.label) { go(PanelPage.Codec) }
            PanelRow("视频传输", settings.videoTransport.label) { go(PanelPage.VideoTransport) }
            PanelToggle(
                "4:4:4 清晰文字",
                can444 && settings.chroma444,
                when {
                    !decodes444 -> "这台设备不能硬件解码"
                    settings.codec == CodecPref.H264 -> "要用 HEVC 编码"
                    else -> "小字和彩色文字更清楚，码率更高"
                },
                ready && can444,
            ) { change(settings.copy(chroma444 = !settings.chroma444)) }
            PanelToggle("光标画进视频", settings.cursorInVideo, enabled = ready) {
                change(settings.copy(cursorInVideo = !settings.cursorInVideo))
            }
        }
        PanelNote(
            "画面按手机屏幕的大小传，放大后自动换成更清楚的一档，不用手动调分辨率。",
            Modifier.padding(horizontal = 4.dp),
        )
    }

    @Composable
    fun SuperScreens() {
        PanelNote(
            "对方的窗口集中到一块选定大小的虚拟显示器上，实体显示器不出画面。再点一次恢复。",
            Modifier.padding(horizontal = 4.dp),
        )
        PanelCard {
            engine.superScreens(info.hostOs).forEach { (index, label) ->
                PanelChoice(label, chosen = session.superScreen == index) { engine.pickSuperScreen(index) }
            }
        }
    }

    @Composable
    fun Codec() {
        val hevc = ui.codecSummary?.hevcAvailable != false
        PanelCard {
            CodecPref.entries.filter { it != CodecPref.Hevc || hevc }.forEach { c ->
                PanelChoice(
                    c.label,
                    chosen = c == settings.codec,
                    detail = if (c == CodecPref.Auto) "两边都支持时用 HEVC" else null,
                    enabled = ready,
                ) { change(settings.copy(codec = c)) }
            }
        }
    }

    @Composable
    fun VideoTransportPage() {
        PanelCard {
            VideoTransport.entries.forEach { t ->
                PanelChoice(
                    t.label,
                    chosen = t == settings.videoTransport,
                    detail = when (t) {
                        VideoTransport.Auto -> "默认 UDP，持续丢包时自动切到 TCP"
                        VideoTransport.Tcp -> "视频走 TCP（声音与鼠标仍在 UDP）"
                        VideoTransport.Udp -> "始终用 UDP"
                    },
                    enabled = ready,
                ) { change(settings.copy(videoTransport = t)) }
            }
        }
    }

    @Composable
    fun MaxResolution() {
        PanelCard {
            Resolution.entries.forEach { r ->
                PanelChoice(r.label, chosen = r == settings.maxResolution, enabled = ready) {
                    change(settings.copy(maxResolution = r))
                }
            }
        }
        PanelNote("一般不用限制。对方显卡编码太慢、帧率上不去时再选低一档。", Modifier.padding(horizontal = 4.dp))
    }

    // ---- 安全 ----

    @Composable
    fun Security() {
        val pickImage = rememberLauncherForActivityResult(ActivityResultContracts.GetContent()) { uri ->
            if (uri != null) engine.setPrivacyImageFromUri(uri)
        }
        val cover = info.can(UulanNative.CAP_PRIVACY_COVER)
        val dark = info.can(UulanNative.CAP_PRIVACY_DISPLAYS_OFF)
        if (cover || dark) {
            PanelCard {
                if (cover) {
                    PanelToggle("隐私屏", session.privacyOn, "对方屏幕盖黑，这边照常看到桌面", session.privacySupported) {
                        engine.togglePrivacy()
                    }
                }
                if (dark) {
                    PanelToggle("熄屏", session.displaysOff, "对方的显示器不出画面，断开后自动恢复", session.privacySupported) {
                        engine.toggleDisplaysOff()
                    }
                }
            }
        }
        if (!session.privacySupported || !(cover || dark)) {
            PanelNote("对方系统不支持隐私屏", Modifier.padding(horizontal = 4.dp))
        }
        if (info.can(UulanNative.CAP_PRIVACY_IMAGE)) {
            PanelCard {
                PanelRow("隐私屏图片", if (ui.hasPrivacyImage) "更换" else "选择图片", goesOn = false) {
                    pickImage.launch("image/*")
                }
                if (ui.hasPrivacyImage) {
                    PanelRow("恢复黑屏", goesOn = false, tint = PanelStyle.Warning) { engine.clearPrivacyImage() }
                }
            }
        }
    }

    // ---- 鼠标与键盘 ----

    @Composable
    fun Input() {
        PanelHeading("鼠标")
        PanelCard {
            PanelSlider("指针速度", prefs.sensitivity, 0.25f..2.5f, 0.05f, { "${String.format("%.2f", it)}×" }) { v ->
                engine.updateMobilePrefs { it.copy(sensitivity = v) }
            }
            PanelToggle("自然滚动", prefs.naturalScroll, "双指滑动时，画面跟着手指走") {
                engine.updateMobilePrefs { it.copy(naturalScroll = !it.naturalScroll) }
            }
            PanelToggle("震动反馈", prefs.hapticFeedback) {
                engine.updateMobilePrefs { it.copy(hapticFeedback = !it.hapticFeedback) }
            }
        }
        PanelHeading("键盘")
        PanelCard {
            // For a real keyboard on this phone or tablet, whose keys are a PC's.
            if (info.hostOs == UulanNative.OS_MAC) {
                PanelToggle("Ctrl 与 ⌘ 互换", settings.swapCtrlCmd) { engine.toggleSwapCtrlCmd() }
            }
            PanelRow("释放所有按键", goesOn = false) {
                engine.releaseAllInput()
                engine.showNotice("已释放所有按键")
            }
        }
    }

    // ---- 更多 ----

    @Composable
    fun More() {
        PanelCard {
            PanelRow(PanelPage.Files.title) { go(PanelPage.Files) }
            PanelRow(PanelPage.Network.title, "${session.stats.rttMs} ms") { go(PanelPage.Network) }
            PanelRow(PanelPage.Toolbar.title, prefs.toolbarHiding.label) { go(PanelPage.Toolbar) }
        }
        PanelCard {
            PanelToggle("剪贴板同步", settings.clipboard, enabled = ready) {
                change(settings.copy(clipboard = !settings.clipboard))
            }
            PanelToggle("保持屏幕常亮", prefs.keepScreenOn) {
                engine.updateMobilePrefs { it.copy(keepScreenOn = !it.keepScreenOn) }
            }
        }
    }

    @Composable
    fun Files(actions: PanelActions) {
        val pickFiles = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
            if (uris.isNotEmpty()) {
                actions.close()
                engine.sendUris(uris)
            }
        }
        PanelCard {
            PanelRow("发送文件…", goesOn = false) { pickFiles.launch(arrayOf("*/*")) }
            PanelRow("从对方下载…", goesOn = false) {
                actions.close()
                actions.browseFiles()
            }
            if (info.can(UulanNative.CAP_FILE_PULL)) {
                PanelRow("接收对方复制的文件", goesOn = false) { engine.pullRemoteClipboardFiles() }
            }
        }
        if (session.transfers.isNotEmpty()) {
            PanelCard {
                PanelRow("取消所有传输", goesOn = false, tint = PanelStyle.Danger) { engine.cancelAllTransfers() }
            }
        }
    }

    @Composable
    fun Network(elapsedSeconds: Long) {
        val s = session.stats
        PanelCard {
            Fact("往返延迟", "${s.rttMs} ms")
            Fact("画面", "${s.width}×${s.height}")
            Fact("帧率", "${s.fps} 帧")
            Fact("码率", "${String.format("%.1f", s.mbps)} Mbit/s")
            Fact("编码", s.codecLabel)
            if (s.decodeMs > 0.0) Fact("解码", "${String.format("%.1f", s.decodeMs)} ms")
            Fact("对方", info.hostName.ifBlank { session.host })
            Fact("已连接", DisplaySwitcher.formatDuration(elapsedSeconds))
        }
        PanelCard {
            PanelToggle("在画面旁显示统计", settings.showStats) { engine.toggleShowStats() }
        }
    }

    @Composable
    private fun Fact(name: String, value: String) {
        Row(
            Modifier.fillMaxWidth().heightIn(min = 38.dp).padding(horizontal = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(name, color = Color.White, fontSize = 13.5.sp)
            Text(
                value,
                color = PanelStyle.Secondary,
                fontSize = 13.5.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.padding(start = 12.dp),
            )
        }
    }

    @Composable
    fun Toolbar() {
        PanelCard {
            ToolbarHiding.entries.forEach { h ->
                PanelChoice(h.label, chosen = h == prefs.toolbarHiding) {
                    engine.updateMobilePrefs { it.copy(toolbarHiding = h) }
                }
            }
        }
        PanelNote("收起后屏幕边上留一个小标签，点它工具栏就回来，几秒不用再自己收起。", Modifier.padding(horizontal = 4.dp))
    }
}
