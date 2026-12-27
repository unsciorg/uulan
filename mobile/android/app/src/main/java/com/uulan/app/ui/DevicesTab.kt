package com.uulan.app.ui

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.calculateEndPadding
import androidx.compose.foundation.layout.calculateStartPadding
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.uulan.app.BuildConfig
import com.uulan.app.core.AppUpdate
import com.uulan.app.core.MainUiState
import com.uulan.app.core.SessionEngine
import com.uulan.app.model.AddressParser
import com.uulan.app.model.ConnectionPreset
import com.uulan.app.model.DiscoveredHost
import com.uulan.app.model.DisplayInfo
import com.uulan.app.model.SavedHost
import com.uulan.app.model.SecondScreenLabels
import com.uulan.app.model.SecondScreenState
import com.uulan.app.model.StreamSettings
import top.yukonga.miuix.kmp.basic.BasicComponent
import top.yukonga.miuix.kmp.basic.Button
import top.yukonga.miuix.kmp.basic.ButtonDefaults
import top.yukonga.miuix.kmp.basic.Card
import top.yukonga.miuix.kmp.basic.CardDefaults
import top.yukonga.miuix.kmp.basic.Icon
import top.yukonga.miuix.kmp.basic.IconButton
import top.yukonga.miuix.kmp.basic.PullToRefresh
import top.yukonga.miuix.kmp.basic.ScrollBehavior
import top.yukonga.miuix.kmp.basic.SmallTitle
import top.yukonga.miuix.kmp.basic.Surface
import top.yukonga.miuix.kmp.basic.Text
import top.yukonga.miuix.kmp.basic.TextButton
import top.yukonga.miuix.kmp.basic.TextField
import top.yukonga.miuix.kmp.basic.rememberPullToRefreshState
import top.yukonga.miuix.kmp.icon.MiuixIcons
import top.yukonga.miuix.kmp.icon.symbol.Computer
import top.yukonga.miuix.kmp.icon.symbol.Delete
import top.yukonga.miuix.kmp.icon.symbol.Desktop
import top.yukonga.miuix.kmp.icon.symbol.EyeProtection
import top.yukonga.miuix.kmp.icon.symbol.SearchDevice
import top.yukonga.miuix.kmp.preference.CheckboxPreference
import top.yukonga.miuix.kmp.preference.WindowDropdownPreference
import top.yukonga.miuix.kmp.symbol.rememberSymbolPainter
import top.yukonga.miuix.kmp.theme.MiuixTheme
import top.yukonga.miuix.kmp.utils.overScrollVertical
import top.yukonga.miuix.kmp.window.WindowDialog

data class ConnectTarget(
    val endpoint: String,
    val title: String,
    val osLabel: String,
    val savedPassword: String,
    val displays: List<DisplayInfo> = emptyList(),
    val initialDisplayId: Int = 0,
    val nativeWidth: Int = 0,
    val nativeHeight: Int = 0,
    /** Why it can't take a second screen now, or null. */
    val noSecondScreen: String? = null,
)

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun DevicesTab(
    uiState: MainUiState,
    engine: SessionEngine,
    paddingValues: PaddingValues,
    scrollBehavior: ScrollBehavior,
    showManualDialog: Boolean,
    onDismissManualDialog: () -> Unit,
    onOpenManualDialog: () -> Unit,
) {
    val layoutDirection = LocalLayoutDirection.current
    val uriHandler = LocalUriHandler.current
    val pullState = rememberPullToRefreshState()
    var pendingTarget by remember { mutableStateOf<ConnectTarget?>(null) }
    val labels = engine.secondScreenLabels
    val prefs = uiState.mobilePrefs
    fun screenIf(asScreen: Boolean) = if (asScreen) SecondScreenState(portrait = prefs.screenPortrait) else null

    val hevc444Available = uiState.codecSummary?.hevc444Available == true
    val activePreset = ConnectionPreset.matching(uiState.config.settings, hevc444Available)

    val startInset = paddingValues.calculateStartPadding(layoutDirection)
    val endInset = paddingValues.calculateEndPadding(layoutDirection)
    val topInset = paddingValues.calculateTopPadding()
    val bottomInset = paddingValues.calculateBottomPadding()

    PullToRefresh(
        isRefreshing = uiState.discovering,
        onRefresh = { engine.refreshDiscovery() },
        pullToRefreshState = pullState,
        contentPadding = PaddingValues(top = topInset),
        topAppBarScrollBehavior = scrollBehavior,
    ) {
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
            uiState.update.banner?.let { update ->
                item(key = "update_banner") {
                    CenteredColumn {
                        UpdateBanner(
                            update = update,
                            onOpen = { runCatching { uriHandler.openUri(update.url) } },
                            onSkip = { engine.skipUpdate() },
                            onLater = { engine.dismissUpdate() },
                        )
                    }
                }
            }

            if (!uiState.connectError.isNullOrBlank()) {
                item(key = "error_banner") {
                    CenteredColumn {
                        Card(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(bottom = 12.dp),
                            colors = CardDefaults.defaultColors(
                                color = MiuixTheme.colorScheme.errorContainer,
                            ),
                            insideMargin = PaddingValues(14.dp),
                            onClick = { engine.clearConnectError() },
                        ) {
                            Text(
                                text = uiState.connectError,
                                color = MiuixTheme.colorScheme.onErrorContainer,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                            )
                            Spacer(Modifier.height(4.dp))
                            Text(
                                text = "轻触关闭提示",
                                color = MiuixTheme.colorScheme.onErrorContainer.copy(alpha = 0.75f),
                                fontSize = 12.sp,
                            )
                        }
                    }
                }
            }

            item(key = "presets_section") {
                CenteredColumn {
                    SmallTitle(text = "连接预设")
                    Card(
                        modifier = Modifier.fillMaxWidth(),
                        insideMargin = PaddingValues(14.dp),
                    ) {
                        FlowRow(
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            ConnectionPreset.ALL.forEach { preset ->
                                val title = if (preset.chroma444 && !hevc444Available) {
                                    "原画 90fps"
                                } else {
                                    preset.name
                                }
                                PresetChip(
                                    title = title,
                                    selected = activePreset?.id == preset.id,
                                    onClick = {
                                        engine.updateSettings { cur ->
                                            cur.copy(
                                                fps = preset.fps,
                                                quality = preset.quality,
                                                codec = preset.codec,
                                                chroma444 = if (hevc444Available) preset.chroma444 else false,
                                            )
                                        }
                                    },
                                )
                            }
                        }
                        Spacer(Modifier.height(10.dp))
                        val s = uiState.config.settings
                        Text(
                            text = activePreset?.let {
                                if (it.chroma444 && !hevc444Available) "90 fps · 原画 · 本机不支持 4:4:4" else it.summary
                            } ?: "当前：${s.fps} fps · ${s.quality.label} · ${s.codec.label}" +
                                if (s.chroma444) " · 4:4:4" else "",
                            fontSize = 12.sp,
                            color = MiuixTheme.colorScheme.onSurfaceVariantSummary,
                        )
                    }
                    Spacer(Modifier.height(8.dp))
                }
            }

            item(key = "discovered_section") {
                CenteredColumn {
                    SmallTitle(
                        text = if (uiState.discovering) "局域网设备（正在扫描…）" else "局域网设备",
                    )
                    Card(modifier = Modifier.fillMaxWidth()) {
                        if (uiState.discovered.isEmpty()) {
                            BasicComponent(
                                title = if (uiState.discovering) "正在搜索局域网内的 uulan 设备…" else "未发现局域网设备",
                                summary = "请确认被控端已打开「允许被控」并处于同一局域网，下拉刷新或点击右上角手动连接",
                                startAction = {
                                    Icon(
                                        painter = rememberSymbolPainter(MiuixIcons.Symbol.SearchDevice),
                                        contentDescription = null,
                                        tint = MiuixTheme.colorScheme.onSurfaceVariantSummary,
                                        modifier = Modifier.padding(end = 14.dp).size(24.dp),
                                    )
                                },
                                onClick = { engine.refreshDiscovery() },
                            )
                        } else {
                            uiState.discovered.forEach { host ->
                                DiscoveredHostRow(
                                    host = host,
                                    hasSavedPassword = engine.savedPasswordFor(host.addr, host.port).isNotEmpty(),
                                    asScreen = "${host.addr}:${host.port}" in prefs.screenOf,
                                    onClick = {
                                        val native = host.primaryDisplaySize
                                        val savedDisp = uiState.config.hosts
                                            .firstOrNull { it.addr == host.addr && it.port == host.port }?.displayId ?: 0
                                        pendingTarget = ConnectTarget(
                                            endpoint = if (host.port == SavedHost.DEFAULT_PORT) host.addr else "${host.addr}:${host.port}",
                                            title = host.name.ifBlank { host.addr },
                                            osLabel = host.osLabel,
                                            savedPassword = engine.savedPasswordFor(host.addr, host.port),
                                            displays = host.displays,
                                            initialDisplayId = savedDisp,
                                            nativeWidth = native?.first ?: 0,
                                            nativeHeight = native?.second ?: 0,
                                            noSecondScreen = noSecondScreen(host.secondScreen),
                                        )
                                    },
                                )
                            }
                        }
                    }
                    Spacer(Modifier.height(8.dp))
                }
            }

            item(key = "manual_quick") {
                CenteredColumn {
                    SmallTitle(text = "快速直连")
                    Card(
                        modifier = Modifier.fillMaxWidth(),
                        insideMargin = PaddingValues(14.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    text = "输入 IP 或 IP:端口直连",
                                    fontSize = 15.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = MiuixTheme.colorScheme.onSurface,
                                )
                                Spacer(Modifier.height(2.dp))
                                Text(
                                    text = "默认端口 ${SavedHost.DEFAULT_PORT}，支持局域网与子网直连",
                                    fontSize = 12.sp,
                                    color = MiuixTheme.colorScheme.onSurfaceVariantSummary,
                                )
                            }
                            Spacer(Modifier.width(12.dp))
                            Button(
                                onClick = onOpenManualDialog,
                                colors = ButtonDefaults.buttonColorsPrimary(),
                            ) {
                                Text(
                                    text = "输入地址",
                                    style = MiuixTheme.textStyles.button,
                                    color = MiuixTheme.colorScheme.onPrimary,
                                )
                            }
                        }
                    }
                    Spacer(Modifier.height(8.dp))
                }
            }

            if (uiState.config.hosts.isNotEmpty()) {
                item(key = "saved_section") {
                    CenteredColumn {
                        SmallTitle(text = "最近连接")
                        Card(modifier = Modifier.fillMaxWidth()) {
                            uiState.config.hosts.forEach { saved ->
                                val endpoint = if (saved.port == SavedHost.DEFAULT_PORT) saved.addr else "${saved.addr}:${saved.port}"
                                val osText = when (saved.os) {
                                    1 -> "Windows"
                                    0 -> "macOS"
                                    else -> "未知系统"
                                }
                                BasicComponent(
                                    title = saved.name.ifBlank { saved.addr },
                                    summary = "$endpoint · $osText" + (if (saved.password.isNotEmpty()) " · 已记住密码" else "") +
                                        if ("${saved.addr}:${saved.port}" in prefs.screenOf) " · 上次当副屏" else "",
                                    startAction = {
                                        Icon(
                                            painter = rememberSymbolPainter(
                                                if (saved.os == 1) MiuixIcons.Symbol.Desktop else MiuixIcons.Symbol.Computer,
                                            ),
                                            contentDescription = null,
                                            tint = MiuixTheme.colorScheme.primary,
                                            modifier = Modifier.padding(end = 14.dp).size(24.dp),
                                        )
                                    },
                                    endActions = {
                                        IconButton(onClick = { engine.removeSavedHost(saved) }) {
                                            Icon(
                                                painter = rememberSymbolPainter(MiuixIcons.Symbol.Delete),
                                                contentDescription = "删除记录",
                                                tint = MiuixTheme.colorScheme.onSurfaceVariantSummary,
                                            )
                                        }
                                    },
                                    onClick = {
                                        val discMatch = uiState.discovered.firstOrNull {
                                            it.addr == saved.addr && it.port == saved.port
                                        }
                                        val native = discMatch?.primaryDisplaySize
                                        pendingTarget = ConnectTarget(
                                            endpoint = endpoint,
                                            title = saved.name.ifBlank { saved.addr },
                                            osLabel = osText,
                                            savedPassword = saved.password,
                                            displays = discMatch?.displays.orEmpty(),
                                            initialDisplayId = saved.displayId,
                                            nativeWidth = native?.first ?: 0,
                                            nativeHeight = native?.second ?: 0,
                                            noSecondScreen = noSecondScreen(discMatch?.secondScreen.orEmpty()),
                                        )
                                    },
                                )
                            }
                        }
                    }
                }
            }
        }
    }

    // Manual IP / IP:Port Dialog
    if (showManualDialog) {
        ManualConnectDialog(
            savedHosts = uiState.config.hosts,
            connecting = uiState.connecting,
            labels = labels,
            wasScreen = { it in prefs.screenOf },
            onDismiss = onDismissManualDialog,
            onConnect = { addr, password, rememberPwd, asScreen ->
                onDismissManualDialog()
                engine.connectEndpoint(
                    rawAddr = addr,
                    password = password,
                    rememberPassword = rememberPwd,
                    presetSettings = applyPresetToSettings(uiState.config.settings, activePreset, hevc444Available),
                    secondScreen = screenIf(asScreen),
                )
            },
        )
    }

    // Password + Remember Password Dialog for Discovered/Saved Host
    pendingTarget?.let { target ->
        ConnectPasswordDialog(
            target = target,
            connecting = uiState.connecting,
            labels = labels,
            wasScreen = AddressParser.parseHostPort(target.endpoint)?.let { "${it.host}:${it.port}" in prefs.screenOf } == true,
            onDismiss = { pendingTarget = null },
            onConnect = { password, rememberPwd, displayId, nativeW, nativeH, asScreen ->
                pendingTarget = null
                engine.connectEndpoint(
                    rawAddr = target.endpoint,
                    password = password,
                    rememberPassword = rememberPwd,
                    hostNameHint = target.title,
                    displayId = displayId,
                    nativeWidth = nativeW,
                    nativeHeight = nativeH,
                    presetSettings = applyPresetToSettings(uiState.config.settings, activePreset, hevc444Available),
                    secondScreen = screenIf(asScreen),
                )
            },
        )
    }
}

/** 有新版本时设备页顶上的提示：去 GitHub 发布页下 APK，直接安装覆盖。 */
@Composable
private fun UpdateBanner(
    update: AppUpdate,
    onOpen: () -> Unit,
    onSkip: () -> Unit,
    onLater: () -> Unit,
) {
    val dim = MiuixTheme.colorScheme.onSurfaceVariantSummary
    Card(
        modifier = Modifier
            .fillMaxWidth()
            .padding(bottom = 12.dp),
        insideMargin = PaddingValues(14.dp),
    ) {
        Text(
            text = if (update.nightly) "有新的测试版（${update.version}）" else "uulan 有新版本 ${update.version}",
            color = MiuixTheme.colorScheme.primary,
            fontSize = 16.sp,
            fontWeight = FontWeight.Medium,
        )
        Spacer(Modifier.height(4.dp))
        Text(
            text = buildString {
                append("当前是 ${BuildConfig.VERSION_NAME}")
                if (update.date.isNotEmpty()) append("，新版 ${update.date} 发布")
                append("。到 GitHub 下载 ${update.asset} 直接安装（覆盖现在这个），设置和连过的电脑都会保留。")
            },
            color = dim,
            fontSize = 13.sp,
        )
        Spacer(Modifier.height(10.dp))
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            TextButton(
                text = "稍后",
                onClick = onLater,
                modifier = Modifier.weight(1f),
            )
            TextButton(
                text = "前往下载",
                colors = ButtonDefaults.textButtonColorsPrimary(),
                onClick = onOpen,
                modifier = Modifier.weight(1f),
            )
        }
        Text(
            text = "跳过这个版本",
            color = dim,
            fontSize = 13.sp,
            modifier = Modifier
                .align(Alignment.CenterHorizontally)
                .clip(RoundedCornerShape(8.dp))
                .clickable(onClick = onSkip)
                .padding(horizontal = 12.dp, vertical = 8.dp),
        )
    }
}

@Composable
private fun CenteredColumn(content: @Composable () -> Unit) {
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

@Composable
private fun PresetChip(
    title: String,
    selected: Boolean,
    onClick: () -> Unit,
) {
    Surface(
        modifier = Modifier.clip(RoundedCornerShape(10.dp)),
        shape = RoundedCornerShape(10.dp),
        color = if (selected) MiuixTheme.colorScheme.primaryContainer else MiuixTheme.colorScheme.secondaryContainer,
        onClick = onClick,
    ) {
        Text(
            text = title,
            fontSize = 13.sp,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
            color = if (selected) MiuixTheme.colorScheme.onPrimaryContainer else MiuixTheme.colorScheme.onSecondaryContainer,
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 7.dp),
        )
    }
}

@Composable
private fun DiscoveredHostRow(
    host: DiscoveredHost,
    hasSavedPassword: Boolean,
    asScreen: Boolean,
    onClick: () -> Unit,
) {
    val endpoint = if (host.port == SavedHost.DEFAULT_PORT) host.addr else "${host.addr}:${host.port}"
    val resText = host.primaryDisplaySize?.let { "${it.first}×${it.second}" }
    val summary = buildString {
        append(endpoint)
        append(" · ")
        append(host.osLabel)
        if (resText != null) append(" · $resText")
        if (hasSavedPassword) append(" · 已记住密码")
    }
    BasicComponent(
        title = host.name.ifBlank { host.addr },
        summary = summary,
        startAction = {
            Icon(
                painter = rememberSymbolPainter(
                    if (host.os == 1) MiuixIcons.Symbol.Desktop else MiuixIcons.Symbol.Computer,
                ),
                contentDescription = null,
                tint = MiuixTheme.colorScheme.primary,
                modifier = Modifier.padding(end = 14.dp).size(24.dp),
            )
        },
        endActions = {
            Text(
                text = if (asScreen) "当副屏" else "连接",
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                color = MiuixTheme.colorScheme.primary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        },
        onClick = onClick,
    )
}

@Composable
private fun ConnectPasswordDialog(
    target: ConnectTarget,
    connecting: Boolean,
    labels: SecondScreenLabels,
    wasScreen: Boolean,
    onDismiss: () -> Unit,
    onConnect: (password: String, remember: Boolean, displayId: Int?, nativeWidth: Int, nativeHeight: Int, asScreen: Boolean) -> Unit,
) {
    var asScreen by remember(target) { mutableStateOf(wasScreen && target.noSecondScreen == null) }
    var password by remember(target) { mutableStateOf(target.savedPassword) }
    var rememberPwd by remember(target) { mutableStateOf(true) }
    var showPwd by remember { mutableStateOf(false) }
    val displays = target.displays
    val defaultIdx = remember(target) {
        val byId = displays.indexOfFirst { it.id == target.initialDisplayId }
        if (byId >= 0) byId else displays.indexOfFirst { it.main }.coerceAtLeast(0)
    }
    var selectedDisplayIdx by remember(target) { mutableStateOf(defaultIdx) }

    WindowDialog(
        title = "连接到 ${target.title}",
        summary = "${target.endpoint} · ${target.osLabel}",
        show = true,
        onDismissRequest = onDismiss,
    ) {
        Column(modifier = Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            UseChoice(asScreen, labels, target.noSecondScreen) { asScreen = it }
            if (displays.size > 1 && !asScreen) {
                WindowDropdownPreference(
                    title = "目标显示器",
                    items = displays.mapIndexed { i, d ->
                        val mainSuffix = if (d.main) "（主）" else ""
                        "${d.displayLabel(i)} · ${d.width}×${d.height}$mainSuffix"
                    },
                    selectedIndex = selectedDisplayIdx.coerceIn(0, displays.lastIndex),
                    onSelectedIndexChange = { selectedDisplayIdx = it },
                )
            }
            TextField(
                value = password,
                onValueChange = { password = it },
                label = "连接密码",
                useLabelAsPlaceholder = true,
                visualTransformation = if (showPwd) VisualTransformation.None else PasswordVisualTransformation(),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                trailingIcon = {
                    IconButton(onClick = { showPwd = !showPwd }) {
                        Icon(
                            painter = rememberSymbolPainter(MiuixIcons.Symbol.EyeProtection),
                            contentDescription = "显示密码",
                            tint = MiuixTheme.colorScheme.onSurfaceVariantSummary,
                        )
                    }
                },
                modifier = Modifier.fillMaxWidth(),
            )
            CheckboxPreference(
                title = "记住密码",
                summary = "下次连接自动填入",
                checked = rememberPwd,
                onCheckedChange = { rememberPwd = it },
            )
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                TextButton(
                    text = "取消",
                    onClick = onDismiss,
                    modifier = Modifier.weight(1f),
                )
                TextButton(
                    text = startLabel(asScreen, connecting),
                    enabled = !connecting && password.isNotEmpty(),
                    colors = ButtonDefaults.textButtonColorsPrimary(),
                    onClick = {
                        val picked = displays.getOrNull(selectedDisplayIdx)
                        onConnect(
                            password,
                            rememberPwd,
                            picked?.id,
                            picked?.width ?: target.nativeWidth,
                            picked?.height ?: target.nativeHeight,
                            asScreen,
                        )
                    },
                    modifier = Modifier.weight(1f),
                )
            }
        }
    }
}

@Composable
private fun ManualConnectDialog(
    savedHosts: List<SavedHost>,
    connecting: Boolean,
    labels: SecondScreenLabels,
    wasScreen: (endpoint: String) -> Boolean,
    onDismiss: () -> Unit,
    onConnect: (addr: String, password: String, remember: Boolean, asScreen: Boolean) -> Unit,
) {
    var asScreen by remember { mutableStateOf(savedHosts.firstOrNull()?.let { wasScreen("${it.addr}:${it.port}") } == true) }
    var address by remember {
        val first = savedHosts.firstOrNull()
        mutableStateOf(
            if (first == null) "" else if (first.port == SavedHost.DEFAULT_PORT) first.addr else "${first.addr}:${first.port}",
        )
    }
    var password by remember { mutableStateOf(savedHosts.firstOrNull()?.password.orEmpty()) }
    var rememberPwd by remember { mutableStateOf(true) }
    var showPwd by remember { mutableStateOf(false) }

    WindowDialog(
        title = "手动连接设备",
        summary = "输入局域网 IP 或 IP:端口（默认 ${SavedHost.DEFAULT_PORT}）",
        show = true,
        onDismissRequest = onDismiss,
    ) {
        Column(modifier = Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            UseChoice(asScreen, labels, null) { asScreen = it }
            TextField(
                value = address,
                onValueChange = { next ->
                    address = next
                    val parsed = AddressParser.parseHostPort(next)
                    if (parsed != null) {
                        val matched = savedHosts.firstOrNull { it.addr == parsed.host && it.port == parsed.port }
                        if (matched != null && matched.password.isNotEmpty()) {
                            password = matched.password
                        }
                    }
                },
                label = "例如 192.168.1.20 或 192.168.1.20:47800",
                useLabelAsPlaceholder = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri),
                modifier = Modifier.fillMaxWidth(),
            )
            TextField(
                value = password,
                onValueChange = { password = it },
                label = "连接密码",
                useLabelAsPlaceholder = true,
                visualTransformation = if (showPwd) VisualTransformation.None else PasswordVisualTransformation(),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                trailingIcon = {
                    IconButton(onClick = { showPwd = !showPwd }) {
                        Icon(
                            painter = rememberSymbolPainter(MiuixIcons.Symbol.EyeProtection),
                            contentDescription = "显示密码",
                            tint = MiuixTheme.colorScheme.onSurfaceVariantSummary,
                        )
                    }
                },
                modifier = Modifier.fillMaxWidth(),
            )
            CheckboxPreference(
                title = "记住密码",
                checked = rememberPwd,
                onCheckedChange = { rememberPwd = it },
            )
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                TextButton(
                    text = "取消",
                    onClick = onDismiss,
                    modifier = Modifier.weight(1f),
                )
                TextButton(
                    text = startLabel(asScreen, connecting),
                    enabled = !connecting && address.isNotBlank() && password.isNotEmpty(),
                    colors = ButtonDefaults.textButtonColorsPrimary(),
                    onClick = { onConnect(address, password, rememberPwd, asScreen) },
                    modifier = Modifier.weight(1f),
                )
            }
        }
    }
}

private fun startLabel(asScreen: Boolean, connecting: Boolean): String = when {
    connecting -> "连接中…"
    asScreen -> "开始当副屏"
    else -> "连接"
}

private fun applyPresetToSettings(
    base: StreamSettings,
    preset: ConnectionPreset?,
    hevc444Available: Boolean,
): StreamSettings {
    if (preset == null) return base
    return base.copy(
        fps = preset.fps,
        quality = preset.quality,
        codec = preset.codec,
        chroma444 = hevc444Available && preset.chroma444,
    )
}
