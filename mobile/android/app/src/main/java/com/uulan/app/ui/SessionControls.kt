package com.uulan.app.ui

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.painter.Painter
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.min
import androidx.compose.ui.unit.sp
import com.uulan.app.core.ActiveSessionState
import com.uulan.app.core.SessionEngine
import com.uulan.app.core.UulanNative
import com.uulan.app.input.DisplaySwitcher
import com.uulan.app.model.CodecPref
import com.uulan.app.model.FPS_CHOICES
import com.uulan.app.model.MobileControlPrefs
import com.uulan.app.model.Quality
import com.uulan.app.model.Resolution
import com.uulan.app.model.TouchMode
import com.uulan.app.model.TransferItem
import com.uulan.app.model.VideoTransport
import top.yukonga.miuix.kmp.basic.BasicComponent
import top.yukonga.miuix.kmp.basic.ButtonDefaults
import top.yukonga.miuix.kmp.basic.Card
import top.yukonga.miuix.kmp.basic.Icon
import top.yukonga.miuix.kmp.basic.Slider
import top.yukonga.miuix.kmp.basic.SmallTitle
import top.yukonga.miuix.kmp.basic.Surface
import top.yukonga.miuix.kmp.basic.Text
import top.yukonga.miuix.kmp.basic.TextButton
import top.yukonga.miuix.kmp.icon.MiuixIcons
import top.yukonga.miuix.kmp.icon.symbol.Close1
import top.yukonga.miuix.kmp.icon.symbol.Desktop
import top.yukonga.miuix.kmp.icon.symbol.Folder
import top.yukonga.miuix.kmp.icon.symbol.Keyboard
import top.yukonga.miuix.kmp.icon.symbol.Menu
import top.yukonga.miuix.kmp.icon.symbol.Mouse
import top.yukonga.miuix.kmp.icon.symbol.MultiScreen
import top.yukonga.miuix.kmp.icon.symbol.Privacy
import top.yukonga.miuix.kmp.icon.symbol.Refresh
import top.yukonga.miuix.kmp.icon.symbol.Settings
import top.yukonga.miuix.kmp.icon.symbol.ZoomOut
import top.yukonga.miuix.kmp.preference.SwitchPreference
import top.yukonga.miuix.kmp.preference.WindowDropdownPreference
import top.yukonga.miuix.kmp.symbol.rememberSymbolPainter
import top.yukonga.miuix.kmp.theme.MiuixTheme
import kotlin.math.abs
import kotlin.math.roundToInt

private val HudDark = Color(0xCC12151E)
private val HudBorder = Color(0x4DFFFFFF)
/** The landscape quick rail and its folded tab: the picture shows through. */
private val RailGlass = Color(0x8012151E)

@Composable
fun BoxScope.SessionStatsAndNotices(
    session: ActiveSessionState,
    coveredRightPx: Int = 0,
    leftMarginDp: Dp = 0.dp,
    elapsedSeconds: Long = 0L,
) {
    val density = LocalDensity.current
    val coveredRightDp = with(density) { coveredRightPx.toDp() }
    val showLeftMarginStats = session.settings.showStats && leftMarginDp >= 68.dp

    if (showLeftMarginStats) {
        val stats = session.stats
        val resTag = when {
            stats.height > 0 -> "${stats.height}P"
            stats.width > 0 -> "${stats.width}×${stats.height}"
            else -> ""
        }
        val lines = buildList {
            add(DisplaySwitcher.formatDuration(elapsedSeconds))
            add("UDP LAN")
            add("${stats.fps} fps")
            add("${String.format("%.1f", stats.mbps)} Mbps")
            add("RTT ${stats.rttMs}ms")
            if (stats.decodeMs > 0.0) {
                add("dec ${String.format("%.1f", stats.decodeMs)}ms")
            }
            if (resTag.isNotEmpty()) add(resTag)
            if (stats.codecLabel.isNotEmpty()) add(stats.codecLabel)
        }
        Column(
            modifier = Modifier
                .align(Alignment.TopStart)
                .windowInsetsPadding(
                    WindowInsets.displayCutout.only(WindowInsetsSides.Left + WindowInsetsSides.Top),
                )
                .width(leftMarginDp)
                .padding(start = 10.dp, end = 4.dp, top = 16.dp, bottom = 12.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            lines.forEach { line ->
                Text(
                    text = line,
                    color = Color(0xD9FFFFFF),
                    fontSize = 10.sp,
                    lineHeight = 14.sp,
                    fontFamily = FontFamily.Monospace,
                    softWrap = false,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }

    Column(
        modifier = Modifier
            .align(Alignment.TopCenter)
            .windowInsetsPadding(WindowInsets.safeDrawing)
            .padding(top = 8.dp, start = 16.dp, end = 16.dp + coveredRightDp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        if (session.settings.showStats && !showLeftMarginStats) {
            Box(
                modifier = Modifier
                    .clip(RoundedCornerShape(10.dp))
                    .background(HudDark)
                    .border(1.dp, HudBorder, RoundedCornerShape(10.dp))
                    .padding(horizontal = 10.dp, vertical = 5.dp),
            ) {
                Text(
                    text = session.stats.formatLine(),
                    color = Color.White,
                    fontSize = 11.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        if (!session.notice.isNullOrBlank()) {
            Box(
                modifier = Modifier
                    .clip(RoundedCornerShape(12.dp))
                    .background(Color(0xE01A2030))
                    .border(1.dp, HudBorder, RoundedCornerShape(12.dp))
                    .padding(horizontal = 14.dp, vertical = 7.dp),
            ) {
                Text(
                    text = session.notice,
                    color = Color.White,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.Medium,
                )
            }
        }
    }
}

@Composable
fun BoxScope.RightQuickRail(
    session: ActiveSessionState,
    keyboardBarOpen: Boolean,
    hapticEnabled: Boolean,
    onOpenSidebar: () -> Unit,
    onToggleKeyboardBar: () -> Unit,
    onShowDesktop: () -> Unit,
    onShowAllWindows: () -> Unit,
    onSwitchDisplay: (Float) -> Unit,
    onCollapse: () -> Unit,
    onWidthChanged: (Int) -> Unit,
) {
    val density = LocalDensity.current
    val haptic = LocalHapticFeedback.current
    val latestSwitchDisplay by rememberUpdatedState(onSwitchDisplay)
    val shape = RoundedCornerShape(topStart = 16.dp, bottomStart = 16.dp)
    val displays = session.info.displays
    val displayCount = displays.size
    val currentDisplayIdx = displays.indexOfFirst { it.id == session.info.displayId }.coerceAtLeast(0)

    // A see-through panel floating at the right edge (the picture shows through), folded into
    // QuickRailHandle by its last button.
    Column(
        modifier = Modifier
            .align(Alignment.CenterEnd)
            .windowInsetsPadding(
                WindowInsets.safeDrawing.only(
                    WindowInsetsSides.Top + WindowInsetsSides.Bottom + WindowInsetsSides.Right,
                ),
            )
            .padding(vertical = 8.dp)
            .width(68.dp)
            .clip(shape)
            .background(RailGlass)
            .border(1.dp, HudBorder, shape)
            .onGloballyPositioned { coords ->
                onWidthChanged(coords.size.width)
            }
            .pointerInput(displayCount) {
                if (displayCount <= 1) return@pointerInput
                val touchSlop = viewConfiguration.touchSlop
                val thresholdPx = with(density) { 48.dp.toPx() }
                awaitEachGesture {
                    val down = awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
                    val startY = down.position.y
                    var triggered = false
                    var dragging = false
                    while (true) {
                        val event = awaitPointerEvent(pass = PointerEventPass.Initial)
                        val change = event.changes.firstOrNull { it.id == down.id } ?: break
                        if (!change.pressed) break
                        val dy = change.position.y - startY
                        if (!dragging && abs(dy) > touchSlop) {
                            dragging = true
                        }
                        if (dragging) {
                            change.consume()
                            if (!triggered && abs(dy) >= thresholdPx) {
                                triggered = true
                                latestSwitchDisplay(dy)
                            }
                        }
                    }
                }
            }
            .padding(horizontal = 4.dp, vertical = 6.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        if (displayCount > 1) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .clickable {
                        if (hapticEnabled) haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                        onSwitchDisplay(-with(density) { 64.dp.toPx() })
                    }
                    .padding(vertical = 4.dp),
                horizontalArrangement = Arrangement.Center,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Row(horizontalArrangement = Arrangement.spacedBy(3.dp), verticalAlignment = Alignment.CenterVertically) {
                    displays.indices.forEach { idx ->
                        Box(
                            modifier = Modifier
                                .size(if (idx == currentDisplayIdx) 6.dp else 4.dp)
                                .clip(CircleShape)
                                .background(
                                    if (idx == currentDisplayIdx) Color.White else Color(0x66FFFFFF),
                                ),
                        )
                    }
                    Text(
                        text = "${currentDisplayIdx + 1}/$displayCount ↕",
                        color = Color(0xCCFFFFFF),
                        fontSize = 10.sp,
                        maxLines = 1,
                    )
                }
            }
        }

        Column(
            modifier = Modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(2.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            QuickRailButton(
                painter = rememberSymbolPainter(MiuixIcons.Symbol.Settings),
                label = "操作",
                active = false,
                onClick = {
                    if (hapticEnabled) haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                    onOpenSidebar()
                },
            )
            QuickRailButton(
                painter = rememberSymbolPainter(MiuixIcons.Symbol.Keyboard),
                label = "键盘",
                active = keyboardBarOpen,
                onClick = {
                    if (hapticEnabled) haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                    onToggleKeyboardBar()
                },
            )
            QuickRailButton(
                painter = rememberSymbolPainter(MiuixIcons.Symbol.Desktop),
                label = "显示桌面",
                active = false,
                onClick = {
                    if (hapticEnabled) haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                    onShowDesktop()
                },
            )
            QuickRailButton(
                painter = rememberSymbolPainter(MiuixIcons.Symbol.MultiScreen),
                label = "展示所有\n窗口",
                active = false,
                onClick = {
                    if (hapticEnabled) haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                    onShowAllWindows()
                },
            )
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(onClick = onCollapse)
                    .padding(vertical = 6.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(text = "收起 ›", color = Color(0xCCFFFFFF), fontSize = 11.sp, maxLines = 1)
            }
        }
    }
}

/** The landscape quick rail folded away: a small see-through tab on the right edge. */
@Composable
fun BoxScope.QuickRailHandle(onExpand: () -> Unit) {
    val shape = RoundedCornerShape(topStart = 12.dp, bottomStart = 12.dp)
    Box(
        modifier = Modifier
            .align(Alignment.CenterEnd)
            .windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Right))
            .width(24.dp)
            .height(76.dp)
            .clip(shape)
            .background(RailGlass)
            .border(1.dp, HudBorder, shape)
            .clickable(onClick = onExpand),
        contentAlignment = Alignment.Center,
    ) {
        Text(text = "‹", color = Color.White, fontSize = 22.sp, fontWeight = FontWeight.Medium)
    }
}

@Composable
private fun QuickRailButton(
    painter: Painter,
    label: String,
    active: Boolean,
    onClick: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .background(if (active) Color(0x33FFFFFF) else Color.Transparent)
            .clickable(onClick = onClick)
            .padding(vertical = 8.dp, horizontal = 2.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        Icon(
            painter = painter,
            contentDescription = label.replace("\n", ""),
            tint = if (active) Color.White else Color(0xE6FFFFFF),
            modifier = Modifier.size(22.dp),
        )
        Text(
            text = label,
            color = if (active) Color.White else Color(0xD9FFFFFF),
            fontSize = 11.sp,
            lineHeight = 13.sp,
            textAlign = TextAlign.Center,
            maxLines = 2,
        )
    }
}

@Composable
fun BoxScope.TransferBarOverlay(
    transfers: List<TransferItem>,
    coveredRightDp: Dp = 0.dp,
    bottomPaddingDp: Dp = 0.dp,
    onCancel: (dir: String) -> Unit,
) {
    if (transfers.isEmpty()) return
    Column(
        modifier = Modifier
            .align(Alignment.BottomCenter)
            .padding(bottom = bottomPaddingDp)
            .windowInsetsPadding(
                if (bottomPaddingDp > 0.dp) {
                    WindowInsets.displayCutout.only(WindowInsetsSides.Left + WindowInsetsSides.Right)
                } else {
                    WindowInsets.navigationBars.union(WindowInsets.displayCutout)
                },
            )
            .padding(start = 16.dp, end = 16.dp + coveredRightDp, top = 8.dp, bottom = 10.dp)
            .widthIn(max = 460.dp)
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(Color(0xE6141822))
            .border(1.dp, HudBorder, RoundedCornerShape(14.dp))
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        transfers.forEach { item ->
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    val prefix = if (item.dir == "send") "↑" else "↓"
                    Text(
                        text = "$prefix ${item.title}",
                        color = Color.White,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    Spacer(Modifier.size(8.dp))
                    Text(
                        text = if (item.cancelling) "正在取消…" else "取消",
                        color = if (item.cancelling) Color.White.copy(alpha = 0.45f) else Color(0xFF79A8FF),
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        modifier = Modifier
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(enabled = !item.cancelling) { onCancel(item.dir) }
                            .padding(horizontal = 6.dp, vertical = 2.dp),
                    )
                }
                val fraction = (item.fraction ?: 0f).coerceIn(0f, 1f)
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(4.dp)
                        .clip(RoundedCornerShape(2.dp))
                        .background(Color.White.copy(alpha = 0.18f)),
                ) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth(fraction)
                            .height(4.dp)
                            .background(Color(0xFF4C8DFF)),
                    )
                }
                Text(
                    text = item.detail,
                    color = Color.White.copy(alpha = 0.72f),
                    fontSize = 11.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

@Composable
fun FloatingControlBall(
    edgePos: Float,
    snapRight: Boolean,
    onSnapSideChanged: (Boolean) -> Unit,
    onEdgePosCommit: (Float) -> Unit,
    onClick: () -> Unit,
) {
    val density = LocalDensity.current
    BoxWithConstraints(
        modifier = Modifier
            .fillMaxSize()
            .windowInsetsPadding(WindowInsets.safeDrawing)
            .padding(horizontal = 8.dp, vertical = 8.dp),
    ) {
        val ballSizePx = with(density) { 46.dp.toPx() }
        val maxW = (with(density) { maxWidth.toPx() } - ballSizePx).coerceAtLeast(1f)
        val maxH = (with(density) { maxHeight.toPx() } - ballSizePx).coerceAtLeast(1f)

        var verticalFrac by remember(edgePos) { mutableFloatStateOf(edgePos.coerceIn(0.08f, 0.85f)) }
        var dragOffsetX by remember { mutableFloatStateOf(if (snapRight) maxW else 0f) }
        var dragOffsetY by remember { mutableFloatStateOf(maxH * verticalFrac) }
        var dragging by remember { mutableStateOf(false) }

        val displayX = if (dragging) dragOffsetX else if (snapRight) maxW else 0f
        val displayY = if (dragging) dragOffsetY else (maxH * verticalFrac)

        Box(
            modifier = Modifier
                .offset { IntOffset(displayX.roundToInt(), displayY.roundToInt()) }
                .size(46.dp)
                .clip(CircleShape)
                .background(HudDark)
                .border(1.2.dp, HudBorder, CircleShape)
                .pointerInput(maxW, maxH, snapRight) {
                    detectDragGestures(
                        onDragStart = {
                            dragging = true
                            dragOffsetX = if (snapRight) maxW else 0f
                            dragOffsetY = maxH * verticalFrac
                        },
                        onDrag = { change, amount ->
                            change.consume()
                            dragOffsetX = (dragOffsetX + amount.x).coerceIn(0f, maxW)
                            dragOffsetY = (dragOffsetY + amount.y).coerceIn(0f, maxH)
                        },
                        onDragEnd = {
                            dragging = false
                            onSnapSideChanged(dragOffsetX >= maxW / 2f)
                            verticalFrac = (dragOffsetY / maxH).coerceIn(0.05f, 0.9f)
                            onEdgePosCommit(verticalFrac)
                        },
                        onDragCancel = { dragging = false },
                    )
                }
                .clickable(onClick = onClick),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                painter = rememberSymbolPainter(MiuixIcons.Symbol.Menu),
                contentDescription = "打开控制面板",
                tint = Color.White,
                modifier = Modifier.size(22.dp),
            )
        }
    }
}

@Composable
fun SessionControlSidebar(
    visible: Boolean,
    session: ActiveSessionState,
    mobilePrefs: MobileControlPrefs,
    engine: SessionEngine,
    keyboardBarOpen: Boolean,
    virtualMouseOpen: Boolean,
    onToggleKeyboardBar: () -> Unit,
    onToggleVirtualMouse: () -> Unit,
    onOpenFiles: () -> Unit,
    onOpenCombos: () -> Unit,
    onResetZoom: () -> Unit,
    onCoveredWidthChanged: (Int) -> Unit,
    onDismiss: () -> Unit,
) {
    val uiState by engine.state.collectAsState()
    val hevcAvailable = uiState.codecSummary?.hevcAvailable != false
    val hevc444Supported = uiState.codecSummary?.hevc444Available == true
    val settings = session.settings
    val differentOs = session.info.hostOs == UulanNative.OS_MAC
    val privacyImagePicker = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.GetContent(),
    ) { uri ->
        if (uri != null) engine.setPrivacyImageFromUri(uri)
    }

    BoxWithConstraints(modifier = Modifier.fillMaxSize()) {
        val isLandscape = maxWidth > maxHeight
        val sidebarWidth = if (isLandscape) {
            min(248.dp, maxWidth * 0.42f).coerceAtLeast(210.dp)
        } else {
            min(264.dp, maxWidth * 0.72f).coerceAtLeast(220.dp)
        }

        AnimatedVisibility(
            visible = visible,
            modifier = Modifier.align(Alignment.CenterEnd),
            enter = slideInHorizontally(initialOffsetX = { it }) + fadeIn(),
            exit = slideOutHorizontally(targetOffsetX = { it }) + fadeOut(),
        ) {
            Surface(
                modifier = Modifier
                    .width(sidebarWidth)
                    .fillMaxHeight()
                    .onGloballyPositioned { coords ->
                        onCoveredWidthChanged(coords.size.width)
                    },
                color = MiuixTheme.colorScheme.background.copy(alpha = 0.96f),
                shape = RoundedCornerShape(topStart = 18.dp, bottomStart = 18.dp),
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .windowInsetsPadding(
                            WindowInsets.safeDrawing.only(
                                WindowInsetsSides.Top + WindowInsetsSides.Bottom + WindowInsetsSides.Right,
                            ),
                        ),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = 14.dp, end = 8.dp, top = 10.dp, bottom = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = "控制面板",
                                fontSize = 16.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = MiuixTheme.colorScheme.onBackground,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = session.info.hostName.ifBlank { session.host },
                                fontSize = 11.sp,
                                color = MiuixTheme.colorScheme.onSurfaceVariantSummary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        Row(
                            modifier = Modifier
                                .clip(RoundedCornerShape(10.dp))
                                .background(MiuixTheme.colorScheme.secondaryContainer)
                                .clickable(onClick = onDismiss)
                                .padding(horizontal = 10.dp, vertical = 6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Text(
                                text = "收起",
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                                color = MiuixTheme.colorScheme.onSecondaryContainer,
                            )
                            Icon(
                                painter = rememberSymbolPainter(MiuixIcons.Symbol.Close1),
                                contentDescription = "收起控制面板",
                                tint = MiuixTheme.colorScheme.onSecondaryContainer,
                                modifier = Modifier.size(14.dp),
                            )
                        }
                    }

                    Column(
                        modifier = Modifier
                            .weight(1f)
                            .fillMaxWidth()
                            .verticalScroll(rememberScrollState())
                            .padding(horizontal = 10.dp, vertical = 4.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        SmallTitle(text = "快速操作")
                        Card(modifier = Modifier.fillMaxWidth()) {
                            WindowDropdownPreference(
                                title = "触控模式",
                                items = TouchMode.entries.map { it.label },
                                selectedIndex = TouchMode.entries.indexOf(mobilePrefs.touchMode).coerceAtLeast(0),
                                onSelectedIndexChange = { idx ->
                                    engine.updateMobilePrefs { it.copy(touchMode = TouchMode.entries[idx]) }
                                },
                            )
                            Column(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(horizontal = 14.dp, vertical = 8.dp),
                            ) {
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Text(
                                        text = "指针灵敏度",
                                        fontSize = 14.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = MiuixTheme.colorScheme.onSurface,
                                    )
                                    Text(
                                        text = "${String.format("%.2f", mobilePrefs.sensitivity)}×",
                                        fontSize = 12.sp,
                                        color = MiuixTheme.colorScheme.primary,
                                    )
                                }
                                Spacer(Modifier.height(4.dp))
                                Slider(
                                    value = ((mobilePrefs.sensitivity - 0.25f) / 2.25f).coerceIn(0f, 1f),
                                    onValueChange = { frac ->
                                        val sens = (0.25f + frac * 2.25f).coerceIn(0.25f, 2.5f)
                                        val snapped = (sens * 20f).roundToInt() / 20f
                                        engine.updateMobilePrefs { it.copy(sensitivity = snapped) }
                                    },
                                )
                            }
                            SwitchPreference(
                                title = "键盘与修饰条",
                                checked = keyboardBarOpen,
                                startAction = {
                                    Icon(
                                        painter = rememberSymbolPainter(MiuixIcons.Symbol.Keyboard),
                                        contentDescription = null,
                                        tint = MiuixTheme.colorScheme.primary,
                                        modifier = Modifier.padding(end = 10.dp).size(18.dp),
                                    )
                                },
                                onCheckedChange = { onToggleKeyboardBar() },
                            )
                            if (mobilePrefs.touchMode == TouchMode.Direct) {
                                SwitchPreference(
                                    title = "虚拟鼠标浮窗",
                                    checked = virtualMouseOpen,
                                    startAction = {
                                        Icon(
                                            painter = rememberSymbolPainter(MiuixIcons.Symbol.Mouse),
                                            contentDescription = null,
                                            tint = MiuixTheme.colorScheme.primary,
                                            modifier = Modifier.padding(end = 10.dp).size(18.dp),
                                        )
                                    },
                                    onCheckedChange = { onToggleVirtualMouse() },
                                )
                            }
                            BasicComponent(
                                title = "发送组合键",
                                summary = if (session.info.hostOs == UulanNative.OS_WINDOWS) {
                                    "Win、Alt+Tab、任务管理器"
                                } else {
                                    "⌘Tab、Spotlight、强制退出"
                                },
                                onClick = {
                                    onDismiss()
                                    onOpenCombos()
                                },
                            )
                            BasicComponent(
                                title = "文件与剪贴板",
                                summary = "浏览下载或发送文件",
                                startAction = {
                                    Icon(
                                        painter = rememberSymbolPainter(MiuixIcons.Symbol.Folder),
                                        contentDescription = null,
                                        tint = MiuixTheme.colorScheme.primary,
                                        modifier = Modifier.padding(end = 10.dp).size(18.dp),
                                    )
                                },
                                onClick = {
                                    onDismiss()
                                    onOpenFiles()
                                },
                            )
                            if (session.transfers.isNotEmpty()) {
                                BasicComponent(
                                    title = "取消所有传输",
                                    summary = "中止正在进行的上传与下载",
                                    onClick = { engine.cancelAllTransfers() },
                                )
                            }
                            BasicComponent(
                                title = "重置画面缩放",
                                startAction = {
                                    Icon(
                                        painter = rememberSymbolPainter(MiuixIcons.Symbol.ZoomOut),
                                        contentDescription = null,
                                        tint = MiuixTheme.colorScheme.onSurfaceVariantSummary,
                                        modifier = Modifier.padding(end = 10.dp).size(18.dp),
                                    )
                                },
                                onClick = { onResetZoom() },
                            )
                        }

                        if (session.info.displays.size > 1) {
                            SmallTitle(text = "显示器切换")
                            Card(modifier = Modifier.fillMaxWidth()) {
                                val curIdx = session.info.displays.indexOfFirst { it.id == session.info.displayId }.coerceAtLeast(0)
                                WindowDropdownPreference(
                                    title = "当前显示器",
                                    items = session.info.displays.mapIndexed { i, d ->
                                        val mainSuffix = if (d.main) "（主）" else ""
                                        "${d.displayLabel(i)} · ${d.width}×${d.height}$mainSuffix"
                                    },
                                    selectedIndex = curIdx,
                                    startAction = {
                                        Icon(
                                            painter = rememberSymbolPainter(MiuixIcons.Symbol.MultiScreen),
                                            contentDescription = null,
                                            tint = MiuixTheme.colorScheme.primary,
                                            modifier = Modifier.padding(end = 10.dp).size(18.dp),
                                        )
                                    },
                                    onSelectedIndexChange = { idx ->
                                        val picked = session.info.displays[idx]
                                        if (picked.id != session.info.displayId) {
                                            engine.reconnectWith(newDisplayId = picked.id)
                                        }
                                    },
                                )
                            }
                        }

                        SmallTitle(text = "画质与重连")
                        Card(modifier = Modifier.fillMaxWidth()) {
                            WindowDropdownPreference(
                                title = "分辨率",
                                items = Resolution.entries.map { it.label },
                                selectedIndex = Resolution.entries.indexOf(settings.resolution).coerceAtLeast(0),
                                onSelectedIndexChange = { idx ->
                                    val next = Resolution.entries[idx]
                                    if (next != settings.resolution) {
                                        engine.reconnectWith(newSettings = settings.copy(resolution = next))
                                    }
                                },
                            )
                            WindowDropdownPreference(
                                title = "帧率",
                                items = FPS_CHOICES.map { "$it fps" },
                                selectedIndex = FPS_CHOICES.indexOf(settings.fps).coerceAtLeast(0),
                                onSelectedIndexChange = { idx ->
                                    val next = FPS_CHOICES[idx]
                                    if (next != settings.fps) {
                                        engine.reconnectWith(newSettings = settings.copy(fps = next))
                                    }
                                },
                            )
                            WindowDropdownPreference(
                                title = "画质",
                                items = Quality.entries.map { q ->
                                    if (q == Quality.Custom) "自定义 (${settings.customMbps} Mbit/s)" else q.label
                                },
                                selectedIndex = Quality.entries.indexOf(settings.quality).coerceAtLeast(0),
                                onSelectedIndexChange = { idx ->
                                    val next = Quality.entries[idx]
                                    if (next != settings.quality) {
                                        engine.reconnectWith(newSettings = settings.copy(quality = next))
                                    }
                                },
                            )
                            WindowDropdownPreference(
                                title = "编码",
                                items = CodecPref.entries.map { c ->
                                    if (c == CodecPref.Hevc && !hevcAvailable) "${c.label}（不支持硬解）" else c.label
                                },
                                selectedIndex = if (!hevcAvailable && settings.codec == CodecPref.Hevc) {
                                    0
                                } else {
                                    CodecPref.entries.indexOf(settings.codec).coerceAtLeast(0)
                                },
                                onSelectedIndexChange = { idx ->
                                    val next = CodecPref.entries[idx]
                                    if (next == CodecPref.Hevc && !hevcAvailable) {
                                        engine.showNotice("当前设备不支持 HEVC 硬件解码")
                                        return@WindowDropdownPreference
                                    }
                                    if (next != settings.codec) {
                                        engine.reconnectWith(newSettings = settings.copy(codec = next))
                                    }
                                },
                            )
                            WindowDropdownPreference(
                                title = "视频传输",
                                items = VideoTransport.entries.map { it.label },
                                selectedIndex = VideoTransport.entries.indexOf(settings.videoTransport).coerceAtLeast(0),
                                onSelectedIndexChange = { idx ->
                                    val next = VideoTransport.entries[idx]
                                    if (next != settings.videoTransport) {
                                        engine.reconnectWith(newSettings = settings.copy(videoTransport = next))
                                    }
                                },
                            )
                            val allow444 = hevc444Supported && settings.codec != CodecPref.H264
                            SwitchPreference(
                                title = "4:4:4 清晰文字",
                                summary = when {
                                    !hevc444Supported -> "设备不支持 4:4:4 硬解"
                                    settings.codec == CodecPref.H264 -> "仅 H.265 支持 4:4:4"
                                    else -> null
                                },
                                checked = allow444 && settings.chroma444,
                                enabled = allow444,
                                onCheckedChange = { on ->
                                    if (allow444) {
                                        engine.reconnectWith(newSettings = settings.copy(chroma444 = on))
                                    }
                                },
                            )
                            SwitchPreference(
                                title = "声音",
                                checked = settings.audio,
                                onCheckedChange = { on ->
                                    engine.reconnectWith(newSettings = settings.copy(audio = on))
                                },
                            )
                            SwitchPreference(
                                title = "剪贴板同步",
                                checked = settings.clipboard,
                                onCheckedChange = { on ->
                                    engine.reconnectWith(newSettings = settings.copy(clipboard = on))
                                },
                            )
                            SwitchPreference(
                                title = "光标画进视频",
                                checked = settings.cursorInVideo,
                                onCheckedChange = { on ->
                                    engine.reconnectWith(newSettings = settings.copy(cursorInVideo = on))
                                },
                            )
                        }

                        SmallTitle(text = "高级与状态")
                        Card(modifier = Modifier.fillMaxWidth()) {
                            if (session.info.can(UulanNative.CAP_PRIVACY_COVER)) {
                                SwitchPreference(
                                    title = "隐私屏",
                                    summary = if (session.privacySupported) "被控端黑屏" else "对方不支持",
                                    checked = session.privacyOn,
                                    enabled = session.privacySupported,
                                    startAction = {
                                        Icon(
                                            painter = rememberSymbolPainter(MiuixIcons.Symbol.Privacy),
                                            contentDescription = null,
                                            tint = MiuixTheme.colorScheme.primary,
                                            modifier = Modifier.padding(end = 10.dp).size(18.dp),
                                        )
                                    },
                                    onCheckedChange = { engine.togglePrivacy() },
                                )
                            }
                            if (session.info.can(UulanNative.CAP_PRIVACY_DISPLAYS_OFF)) {
                                SwitchPreference(
                                    title = "熄屏",
                                    summary = if (session.privacySupported) "对方显示器不出画面，操作照常" else "对方不支持",
                                    checked = session.displaysOff,
                                    enabled = session.privacySupported,
                                    startAction = {
                                        Icon(
                                            painter = rememberSymbolPainter(MiuixIcons.Symbol.Desktop),
                                            contentDescription = null,
                                            tint = MiuixTheme.colorScheme.primary,
                                            modifier = Modifier.padding(end = 10.dp).size(18.dp),
                                        )
                                    },
                                    onCheckedChange = { engine.toggleDisplaysOff() },
                                )
                            }
                            if (session.info.can(UulanNative.CAP_SUPER_SCREEN) && engine.superScreenLabels.isNotEmpty()) {
                                WindowDropdownPreference(
                                    title = "超级屏",
                                    items = listOf("关闭") + engine.superScreenLabels,
                                    selectedIndex = session.superScreen + 1,
                                    onSelectedIndexChange = { idx ->
                                        when {
                                            idx == 0 && session.superScreen >= 0 -> engine.pickSuperScreen(session.superScreen)
                                            idx > 0 && idx - 1 != session.superScreen -> engine.pickSuperScreen(idx - 1)
                                        }
                                    },
                                )
                            }
                            if (session.info.can(UulanNative.CAP_PRIVACY_IMAGE)) {
                                BasicComponent(
                                    title = "隐私屏图片",
                                    summary = if (uiState.hasPrivacyImage) "已设置图片（点此更换）" else "默认黑屏（点此选图）",
                                    onClick = { privacyImagePicker.launch("image/*") },
                                )
                                if (uiState.hasPrivacyImage) {
                                    BasicComponent(
                                        title = "恢复隐私屏黑屏",
                                        onClick = { engine.clearPrivacyImage() },
                                    )
                                }
                            }
                            SwitchPreference(
                                title = "游戏模式",
                                checked = session.gameMode,
                                onCheckedChange = { engine.toggleGameMode() },
                            )
                            SwitchPreference(
                                title = "统计浮窗",
                                checked = settings.showStats,
                                onCheckedChange = { engine.toggleShowStats() },
                            )
                            SwitchPreference(
                                title = "自然滚轮",
                                checked = mobilePrefs.naturalScroll,
                                onCheckedChange = { on ->
                                    engine.updateMobilePrefs { it.copy(naturalScroll = on) }
                                },
                            )
                            if (differentOs) {
                                SwitchPreference(
                                    title = "Ctrl ↔ Command",
                                    checked = settings.swapCtrlCmd,
                                    onCheckedChange = { engine.toggleSwapCtrlCmd() },
                                )
                            }
                            BasicComponent(
                                title = "刷新画面",
                                startAction = {
                                    Icon(
                                        painter = rememberSymbolPainter(MiuixIcons.Symbol.Refresh),
                                        contentDescription = null,
                                        tint = MiuixTheme.colorScheme.onSurfaceVariantSummary,
                                        modifier = Modifier.padding(end = 10.dp).size(18.dp),
                                    )
                                },
                                onClick = { engine.requestKeyframe(false) },
                            )
                        }

                        Spacer(Modifier.height(4.dp))
                        TextButton(
                            text = "断开连接",
                            colors = ButtonDefaults.textButtonColors(
                                color = MiuixTheme.colorScheme.errorContainer,
                                textColor = MiuixTheme.colorScheme.onErrorContainer,
                            ),
                            onClick = {
                                onDismiss()
                                engine.disconnect()
                            },
                            modifier = Modifier.fillMaxWidth(),
                        )
                        Spacer(Modifier.height(10.dp))
                    }
                }
            }
        }
    }
}
