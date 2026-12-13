package com.uulan.app.ui

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.calculateEndPadding
import androidx.compose.foundation.layout.calculateStartPadding
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.uulan.app.core.MainUiState
import com.uulan.app.core.SessionEngine
import com.uulan.app.model.Appearance
import com.uulan.app.model.CodecPref
import com.uulan.app.model.FPS_CHOICES
import com.uulan.app.model.Quality
import com.uulan.app.model.Resolution
import com.uulan.app.model.TouchMode
import com.uulan.app.model.VideoTransport
import top.yukonga.miuix.kmp.basic.BasicComponent
import top.yukonga.miuix.kmp.basic.Card
import top.yukonga.miuix.kmp.basic.ScrollBehavior
import top.yukonga.miuix.kmp.basic.Slider
import top.yukonga.miuix.kmp.basic.SmallTitle
import top.yukonga.miuix.kmp.basic.Text
import top.yukonga.miuix.kmp.preference.SwitchPreference
import top.yukonga.miuix.kmp.preference.WindowDropdownPreference
import top.yukonga.miuix.kmp.theme.MiuixTheme
import top.yukonga.miuix.kmp.utils.overScrollVertical
import kotlin.math.roundToInt

@Composable
fun SettingsTab(
    uiState: MainUiState,
    engine: SessionEngine,
    paddingValues: PaddingValues,
    scrollBehavior: ScrollBehavior,
) {
    val layoutDirection = LocalLayoutDirection.current
    val settings = uiState.config.settings
    val mobile = uiState.mobilePrefs
    val appearance = uiState.config.ui.appearance
    val privacyImagePicker = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.GetContent(),
    ) { uri ->
        if (uri != null) engine.setPrivacyImageFromUri(uri)
    }

    val startInset = paddingValues.calculateStartPadding(layoutDirection)
    val endInset = paddingValues.calculateEndPadding(layoutDirection)
    val topInset = paddingValues.calculateTopPadding()
    val bottomInset = paddingValues.calculateBottomPadding()

    LazyColumn(
        modifier = Modifier
            .fillMaxSize()
            .nestedScroll(scrollBehavior.nestedScrollConnection)
            .overScrollVertical(),
        overscrollEffect = null,
        contentPadding = PaddingValues(
            top = topInset + 8.dp,
            bottom = bottomInset + 20.dp,
            start = startInset + 12.dp,
            end = endInset + 12.dp,
        ),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        item(key = "video_quality") {
            SettingsCenteredGroup {
                SmallTitle(text = "画质与编码")
                Card(modifier = Modifier.fillMaxWidth()) {
                    WindowDropdownPreference(
                        title = "默认分辨率",
                        summary = "按被控端屏幕比例适配，不放大",
                        items = Resolution.entries.map { it.label },
                        selectedIndex = Resolution.entries.indexOf(settings.resolution).coerceAtLeast(0),
                        onSelectedIndexChange = { idx ->
                            engine.updateSettings { it.copy(resolution = Resolution.entries[idx]) }
                        },
                    )
                    WindowDropdownPreference(
                        title = "目标帧率",
                        items = FPS_CHOICES.map { "$it fps" },
                        selectedIndex = FPS_CHOICES.indexOf(settings.fps).coerceAtLeast(0),
                        onSelectedIndexChange = { idx ->
                            engine.updateSettings { it.copy(fps = FPS_CHOICES[idx]) }
                        },
                    )
                    WindowDropdownPreference(
                        title = "画质档位",
                        items = Quality.entries.map { it.label },
                        selectedIndex = Quality.entries.indexOf(settings.quality).coerceAtLeast(0),
                        onSelectedIndexChange = { idx ->
                            engine.updateSettings { it.copy(quality = Quality.entries[idx]) }
                        },
                    )
                    if (settings.quality == Quality.Custom) {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 16.dp, vertical = 12.dp),
                        ) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.SpaceBetween,
                            ) {
                                Text(
                                    text = "自定义码率",
                                    fontSize = 15.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = MiuixTheme.colorScheme.onSurface,
                                )
                                Text(
                                    text = "${settings.customMbps} Mbit/s",
                                    fontSize = 14.sp,
                                    color = MiuixTheme.colorScheme.primary,
                                )
                            }
                            Spacer(Modifier.height(8.dp))
                            Slider(
                                value = ((settings.customMbps - 2f) / 398f).coerceIn(0f, 1f),
                                onValueChange = { frac ->
                                    val mbps = (2f + frac * 398f).roundToInt().coerceIn(2, 400)
                                    engine.updateSettings { it.copy(customMbps = mbps) }
                                },
                            )
                        }
                    }
                    val hevcAvailable = uiState.codecSummary?.hevcAvailable != false
                    val codecItems = CodecPref.entries.map { c ->
                        if (c == CodecPref.Hevc && !hevcAvailable) "${c.label}（本机不支持硬解）" else c.label
                    }
                    val effectiveCodecIdx = if (!hevcAvailable && settings.codec == CodecPref.Hevc) {
                        0
                    } else {
                        CodecPref.entries.indexOf(settings.codec).coerceAtLeast(0)
                    }
                    WindowDropdownPreference(
                        title = "视频编码",
                        summary = if (hevcAvailable) {
                            "自动模式下 4K 或 4:4:4 优先选择 HEVC"
                        } else {
                            "当前设备不支持 HEVC 硬件解码，已限制使用 H.264"
                        },
                        items = codecItems,
                        selectedIndex = effectiveCodecIdx,
                        onSelectedIndexChange = { idx ->
                            val picked = CodecPref.entries[idx]
                            if (picked == CodecPref.Hevc && !hevcAvailable) return@WindowDropdownPreference
                            engine.updateSettings { it.copy(codec = picked) }
                        },
                    )
                    WindowDropdownPreference(
                        title = "视频传输",
                        summary = "自动：默认 UDP，遇跨网 UDP 限速自动热切 TCP（音频/鼠标仍走 UDP）",
                        items = VideoTransport.entries.map { it.label },
                        selectedIndex = VideoTransport.entries.indexOf(settings.videoTransport).coerceAtLeast(0),
                        onSelectedIndexChange = { idx ->
                            engine.updateSettings { it.copy(videoTransport = VideoTransport.entries[idx]) }
                        },
                    )
                    val hevc444Supported = uiState.codecSummary?.hevc444Available == true
                    val allow444 = hevc444Supported && settings.codec != CodecPref.H264
                    SwitchPreference(
                        title = "4:4:4 清晰文字（办公/代码）",
                        summary = when {
                            !hevc444Supported -> "当前设备不支持 4:4:4 硬件解码"
                            settings.codec == CodecPref.H264 -> "仅 H.265 (HEVC) 支持 4:4:4，请切换为自动或 HEVC"
                            else -> "需要双方硬件编解码支持，不支持时自动回退 4:2:0"
                        },
                        checked = allow444 && settings.chroma444,
                        enabled = allow444,
                        onCheckedChange = { on ->
                            if (allow444) {
                                engine.updateSettings { it.copy(chroma444 = on) }
                            }
                        },
                    )
                }
                Spacer(Modifier.height(8.dp))
            }
        }

        item(key = "audio_clipboard") {
            SettingsCenteredGroup {
                SmallTitle(text = "声音与剪贴板")
                Card(modifier = Modifier.fillMaxWidth()) {
                    SwitchPreference(
                        title = "传输系统声音",
                        summary = "48 kHz 立体声低延迟音频流",
                        checked = settings.audio,
                        onCheckedChange = { on ->
                            engine.updateSettings { it.copy(audio = on) }
                        },
                    )
                    SwitchPreference(
                        title = "剪贴板同步",
                        summary = "文本双向同步，支持文件剪贴板收发",
                        checked = settings.clipboard,
                        onCheckedChange = { on ->
                            engine.updateSettings { it.copy(clipboard = on) }
                        },
                    )
                    SwitchPreference(
                        title = "光标画进视频",
                        summary = "关闭时本地叠加绘制远程光标以获得最低延迟",
                        checked = settings.cursorInVideo,
                        onCheckedChange = { on ->
                            engine.updateSettings { it.copy(cursorInVideo = on) }
                        },
                    )
                    SwitchPreference(
                        title = "Ctrl 与 Command 互换",
                        summary = "外接键盘控制不同系统主机时自动映射快捷键",
                        checked = settings.swapCtrlCmd,
                        onCheckedChange = { on ->
                            engine.updateSettings { it.copy(swapCtrlCmd = on) }
                        },
                    )
                }
                Spacer(Modifier.height(8.dp))
            }
        }

        item(key = "touch_control") {
            SettingsCenteredGroup {
                SmallTitle(text = "触控与操控")
                Card(modifier = Modifier.fillMaxWidth()) {
                    WindowDropdownPreference(
                        title = "默认操控模式",
                        summary = "触控板模式单指移动光标，直触模式点击即操作",
                        items = TouchMode.entries.map { it.label },
                        selectedIndex = TouchMode.entries.indexOf(mobile.touchMode).coerceAtLeast(0),
                        onSelectedIndexChange = { idx ->
                            engine.updateMobilePrefs { it.copy(touchMode = TouchMode.entries[idx]) }
                        },
                    )
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 12.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                text = "光标移动灵敏度",
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = MiuixTheme.colorScheme.onSurface,
                            )
                            Text(
                                text = "${String.format("%.2f", mobile.sensitivity)}×",
                                fontSize = 14.sp,
                                color = MiuixTheme.colorScheme.primary,
                            )
                        }
                        Spacer(Modifier.height(8.dp))
                        Slider(
                            value = ((mobile.sensitivity - 0.25f) / 2.75f).coerceIn(0f, 1f),
                            onValueChange = { frac ->
                                val sens = (0.25f + frac * 2.75f).coerceIn(0.25f, 3.0f)
                                val snapped = (sens * 20f).roundToInt() / 20f
                                engine.updateMobilePrefs { it.copy(sensitivity = snapped) }
                            },
                        )
                    }
                    SwitchPreference(
                        title = "自然滚轮方向",
                        summary = "双指滑动方向与手机列表滚动方向一致",
                        checked = mobile.naturalScroll,
                        onCheckedChange = { on ->
                            engine.updateMobilePrefs { it.copy(naturalScroll = on) }
                        },
                    )
                    SwitchPreference(
                        title = "触觉反馈",
                        summary = "长按右键或拖拽触发轻微震动反馈",
                        checked = mobile.hapticFeedback,
                        onCheckedChange = { on ->
                            engine.updateMobilePrefs { it.copy(hapticFeedback = on) }
                        },
                    )
                    SwitchPreference(
                        title = "会话期间屏幕常亮",
                        summary = "防止远程桌面查看期间自动熄屏断流",
                        checked = mobile.keepScreenOn,
                        onCheckedChange = { on ->
                            engine.updateMobilePrefs { it.copy(keepScreenOn = on) }
                        },
                    )
                }
                Spacer(Modifier.height(8.dp))
            }
        }

        item(key = "appearance_section") {
            SettingsCenteredGroup {
                SmallTitle(text = "外观与界面")
                Card(modifier = Modifier.fillMaxWidth()) {
                    WindowDropdownPreference(
                        title = "主题外观",
                        items = Appearance.entries.map { it.label },
                        selectedIndex = Appearance.entries.indexOf(appearance).coerceAtLeast(0),
                        onSelectedIndexChange = { idx ->
                            engine.updateUiConfig { it.copy(appearance = Appearance.entries[idx]) }
                        },
                    )
                    SwitchPreference(
                        title = "会话中显示统计浮窗",
                        checked = settings.showStats,
                        onCheckedChange = { on ->
                            engine.updateSettings { it.copy(showStats = on) }
                        },
                    )
                    BasicComponent(
                        title = "隐私屏图片",
                        summary = if (uiState.hasPrivacyImage) {
                            "已设置自定义图片，开启隐私屏时将在对方电脑显示（点此更换）"
                        } else {
                            "默认黑屏，开启隐私屏时在对方电脑显示（点此选图）"
                        },
                        onClick = {
                            engine.clearPrivacyImageMessage()
                            privacyImagePicker.launch("image/*")
                        },
                    )
                    if (uiState.hasPrivacyImage) {
                        BasicComponent(
                            title = "恢复隐私屏黑屏",
                            onClick = { engine.clearPrivacyImage() },
                        )
                    }
                    uiState.privacyImageMessage?.let { msg ->
                        Text(
                            text = msg,
                            fontSize = 12.sp,
                            color = MiuixTheme.colorScheme.error,
                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun SettingsCenteredGroup(content: @Composable () -> Unit) {
    Box(
        modifier = Modifier.fillMaxWidth(),
        contentAlignment = Alignment.TopCenter,
    ) {
        Column(
            modifier = Modifier
                .widthIn(max = 720.dp)
                .fillMaxWidth(),
        ) {
            content()
        }
    }
}
