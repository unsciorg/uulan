package com.uulan.app.ui

import android.app.PictureInPictureParams
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.os.SystemClock
import android.util.Rational
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalActivity
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBarsIgnoringVisibility
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import com.uulan.app.core.ActiveSessionState
import com.uulan.app.core.MainUiState
import com.uulan.app.core.SessionEngine
import com.uulan.app.core.UulanNative
import com.uulan.app.input.DisplaySwitcher
import com.uulan.app.model.ToolbarHiding
import com.uulan.app.model.TouchMode
import kotlinx.coroutines.delay

/** How soon a second back gesture must follow the one that opened the controls to disconnect. */
private const val BACK_AGAIN_MS = 2000L

/** How long a rail that hides itself stays out after each use. */
private const val RAIL_OUT_MS = 5000L

/** The rail beside the picture, and along the bottom of a phone held upright. */
private val RailWidth = 76.dp
private val RailHeight = 60.dp

/** Where things go over the picture (in the whole screen's coordinates). */
private class SessionLayout(
    val width: Dp,
    val height: Dp,
    val cutoutLeft: Dp,
    val cutoutTop: Dp,
    val cutoutRight: Dp,
    /** Kept free under the bottom bar, where one swipes up to go home. */
    val homeStrip: Dp,
    val railShown: Boolean,
    val panelOpen: Boolean,
    val dockOpen: Boolean,
    val dockHeight: Dp,
) {
    val wide = width > height

    /** With the part of it under the camera. */
    val railWidth = RailWidth + cutoutRight
    val railHeight = RailHeight + homeStrip
    val panelWidth = minOf(340.dp, maxOf(300.dp, width * 0.36f), width - railWidth)
    val panelHeight = minOf(height * 0.58f, 560.dp)

    /** What lies over the picture. Sideways the panel does not count: it opens over the picture, which
     *  stays where it is. */
    val coveredRight = if (wide && railShown && !dockOpen) railWidth else 0.dp
    val coveredBottom = when {
        dockOpen -> dockHeight
        wide || !railShown -> 0.dp
        else -> railHeight + if (panelOpen) panelHeight else 0.dp
    }

    /** The black beside the picture on the left. */
    fun leftMargin(streamWidth: Int, streamHeight: Int): Dp {
        val pw = if (streamWidth > 0) streamWidth.toFloat() else 16f
        val ph = if (streamHeight > 0) streamHeight.toFloat() else 9f
        val shown = pw * minOf(width.value / pw, height.value / ph)
        val centred = (width.value - shown) / 2
        val left = if (coveredRight > 0.dp) {
            minOf(centred, maxOf(0f, width.value - coveredRight.value - shown))
        } else {
            centred
        }
        return left.dp
    }
}

/** The app is a small window over others (小窗): only the picture is shown. */
@Composable
private fun rememberInSmallWindow(activity: ComponentActivity?): Boolean {
    var small by remember { mutableStateOf(activity?.isInPictureInPictureMode == true) }
    DisposableEffect(activity) {
        val listener = androidx.core.util.Consumer<androidx.core.app.PictureInPictureModeChangedInfo> {
            small = it.isInPictureInPictureMode
        }
        activity?.addOnPictureInPictureModeChangedListener(listener)
        onDispose { activity?.removeOnPictureInPictureModeChangedListener(listener) }
    }
    return small
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun SessionScreen(ui: MainUiState, session: ActiveSessionState, engine: SessionEngine) {
    val prefs = ui.mobilePrefs
    val cursor by engine.cursor.collectAsState()
    val activity = LocalActivity.current as? ComponentActivity
    val smallWindow = rememberInSmallWindow(activity)
    val density = LocalDensity.current
    val haptic = LocalHapticFeedback.current

    var panelOpen by remember { mutableStateOf(false) }
    /** The keyboard dock's open page; null: closed. */
    var dockTab by remember { mutableStateOf<KeyboardTab?>(null) }
    var dockHeightPx by remember { mutableIntStateOf(0) }
    var browsing by remember { mutableStateOf(false) }
    var browsePath by remember(session.host, session.port) { mutableStateOf("") }
    var elapsedSeconds by remember { mutableLongStateOf(0L) }
    var zoom by remember { mutableFloatStateOf(1f) }
    var surface by remember { mutableStateOf<SessionSurfaceView?>(null) }
    val modifiers = remember(engine) { HeldModifiers(engine) }
    // When back last opened the controls: another back within BACK_AGAIN_MS disconnects.
    var backOpenedAt by remember { mutableLongStateOf(0L) }

    // A rail that hides itself comes out for a few seconds at a time.
    var railOut by remember { mutableStateOf(false) }
    var railUses by remember { mutableIntStateOf(0) }
    val railHides = when (prefs.toolbarHiding) {
        ToolbarHiding.Never -> false
        ToolbarHiding.InGameMode -> session.gameMode
        ToolbarHiding.Always -> true
    }
    val keepRailOut: () -> Unit = {
        railOut = true
        railUses += 1
    }
    LaunchedEffect(railUses, panelOpen) {
        if (panelOpen || !railOut) return@LaunchedEffect
        delay(RAIL_OUT_MS)
        railOut = false
    }

    val tick = { if (prefs.hapticFeedback) haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove) }
    val openPanel = {
        railOut = true
        panelOpen = true
    }
    val closePanel = { panelOpen = false }
    val openDock = { tab: KeyboardTab ->
        panelOpen = false
        dockTab = tab
        surface?.showSoftKeyboard(tab == KeyboardTab.Ime)
        Unit
    }
    val closeDock = {
        dockTab = null
        modifiers.release()
        surface?.showSoftKeyboard(false)
        keepRailOut()
    }

    LaunchedEffect(session.host, session.port) {
        elapsedSeconds = 0L
        while (true) {
            delay(1000L)
            elapsedSeconds++
        }
    }
    LaunchedEffect(session.viewOnly) { if (session.viewOnly && dockTab != null) closeDock() }

    // The phone's keyboard was put away by its own key or the back gesture: the bar goes with it.
    val imePx = WindowInsets.ime.getBottom(density)
    var imeWasUp by remember { mutableStateOf(false) }
    LaunchedEffect(imePx > 0) {
        if (imePx > 0) {
            imeWasUp = true
        } else if (imeWasUp) {
            imeWasUp = false
            if (dockTab == KeyboardTab.Ime) closeDock()
        }
    }

    BackHandler {
        val now = SystemClock.uptimeMillis()
        when {
            panelOpen && backOpenedAt != 0L && now - backOpenedAt < BACK_AGAIN_MS -> {
                backOpenedAt = 0L
                panelOpen = false
                engine.disconnect()
            }
            panelOpen -> panelOpen = false
            browsing -> browsing = false
            dockTab != null -> closeDock()
            else -> {
                openPanel()
                backOpenedAt = now
                engine.showNotice("再返回一次断开连接")
            }
        }
    }

    // A session starts sideways, as computer screens are, however the phone is held; 旋转屏幕 turns it.
    var upright by rememberSaveable { mutableStateOf(session.streamHeight > session.streamWidth) }
    LaunchedEffect(upright) {
        activity?.requestedOrientation = if (upright) {
            ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
        } else {
            ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
        }
    }
    DisposableEffect(Unit) {
        onDispose {
            modifiers.release()
            surface?.showSoftKeyboard(false)
            // The phone turns by itself again.
            activity?.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
        }
    }

    BoxWithConstraints(Modifier.fillMaxSize().background(Color.Black)) {
        val direction = LocalLayoutDirection.current
        val cutout = WindowInsets.displayCutout
        val l = SessionLayout(
            width = maxWidth,
            height = maxHeight,
            cutoutLeft = with(density) { cutout.getLeft(density, direction).toDp() },
            cutoutTop = with(density) { cutout.getTop(density).toDp() },
            cutoutRight = with(density) { cutout.getRight(density, direction).toDp() },
            homeStrip = with(density) {
                minOf(WindowInsets.navigationBarsIgnoringVisibility.getBottom(density).toDp(), 24.dp)
            },
            railShown = !smallWindow && (!railHides || railOut || panelOpen),
            panelOpen = panelOpen && !smallWindow,
            dockOpen = dockTab != null && !smallWindow,
            dockHeight = with(density) { dockHeightPx.toDp() },
        )

        AndroidView(
            modifier = Modifier.fillMaxSize(),
            factory = { ctx ->
                SessionSurfaceView(ctx, engine).apply {
                    onKeyboardHiddenByHardware = { dockTab = null }
                    onTyped = { modifiers.release() }
                    onZoomChanged = { zoom = it }
                    surface = this
                }
            },
            update = { view ->
                surface = view
                view.attachDecoder(engine.videoDecoder)
                view.updateRemoteCursor(cursor)
                view.updateSessionProps(
                    pictureWidth = session.streamWidth,
                    pictureHeight = session.streamHeight,
                    fps = session.info.fps,
                    touchMode = prefs.touchMode,
                    sensitivity = prefs.sensitivity,
                    naturalScroll = prefs.naturalScroll,
                    haptic = prefs.hapticFeedback,
                    gameMode = session.gameMode,
                    viewOnly = session.viewOnly,
                    showMouseButtons = prefs.touchMode == TouchMode.Trackpad && prefs.showMouseButtons &&
                        !session.viewOnly && !panelOpen && !smallWindow,
                    // Only what the host granted: hosts that can't draw it keep sending pointer shapes.
                    cursorInVideo = session.info.cursorInVideo,
                    hostIsMac = session.info.hostOs == UulanNative.OS_MAC,
                    swapCtrlCmd = session.settings.swapCtrlCmd,
                    coveredBottomPx = with(density) { l.coveredBottom.roundToPx() },
                    coveredRightPx = with(density) { l.coveredRight.roundToPx() },
                )
            },
        )
        if (smallWindow) return@BoxWithConstraints

        // ---- What only informs ----

        val zoomed = zoom > 1.02f
        val margin = l.leftMargin(session.streamWidth, session.streamHeight)
        // Beside the picture where there is black; a zoomed picture has none left.
        val statsBeside = session.settings.showStats && l.wide && margin >= 68.dp && !zoomed
        if (statsBeside) StatsColumn(session, elapsedSeconds, margin)
        val top = maxOf(l.cutoutTop, 8.dp)
        TopLine(
            stats = if (session.settings.showStats && !statsBeside) session.stats.formatLine() else null,
            // (Sideways, an open panel or keyboard leaves no room for it.)
            zoom = zoom.takeIf { it > 1.05f && (!l.wide || !(l.panelOpen || l.dockOpen)) },
            start = maxOf(l.cutoutLeft, 12.dp),
            end = if (l.wide) maxOf(l.coveredRight, l.cutoutRight) + 8.dp else 8.dp,
            top = top,
            onShowWhole = { surface?.showWhole() },
        )
        session.notice?.takeIf { it.isNotBlank() }?.let {
            Notice(
                it,
                top = top + if (statsBeside) 8.dp else 40.dp,
                coveredRight = if (l.wide && l.panelOpen) l.railWidth + l.panelWidth else l.coveredRight,
            )
        }
        TransferBarOverlay(
            transfers = session.transfers,
            coveredRight = l.coveredRight,
            coveredBottom = l.coveredBottom,
            onCancel = { engine.cancelTransfer(it) },
        )

        // ---- The rail, and the panel beside it ----

        if (l.panelOpen) {
            // A tap beside the panel puts it away, and only that: it is not a click over there.
            Box(Modifier.fillMaxSize().pointerInput(Unit) { detectTapGestures { closePanel() } })
        }

        val railEdge = if (l.wide) Alignment.CenterEnd else Alignment.BottomCenter
        if (!l.railShown && !l.dockOpen) {
            QuickRailHandle(
                horizontal = !l.wide,
                onExpand = {
                    tick()
                    keepRailOut()
                },
                modifier = Modifier.align(railEdge)
                    .padding(end = if (l.wide) l.cutoutRight else 0.dp, bottom = if (l.wide) 0.dp else 6.dp),
            )
        }
        AnimatedVisibility(
            visible = l.panelOpen && !l.dockOpen,
            modifier = Modifier.align(railEdge),
            enter = fadeIn(tween(180)) +
                if (l.wide) slideInHorizontally(tween(220)) { it / 3 } else slideInVertically(tween(220)) { it / 3 },
            exit = fadeOut(tween(150)) +
                if (l.wide) slideOutHorizontally(tween(180)) { it / 3 } else slideOutVertically(tween(180)) { it / 3 },
        ) {
            val place = if (l.wide) {
                Modifier.padding(end = l.railWidth).width(l.panelWidth).fillMaxHeight()
            } else {
                Modifier.padding(bottom = l.railHeight).fillMaxWidth().height(l.panelHeight)
                    .clip(RoundedCornerShape(topStart = 18.dp, topEnd = 18.dp))
            }
            SessionPanel(
                ui = ui,
                session = session,
                engine = engine,
                zoomed = zoomed,
                elapsedSeconds = elapsedSeconds,
                actions = PanelActions(
                    close = closePanel,
                    rotate = { upright = l.wide },
                    smallWindow = activity
                        ?.takeIf { it.packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE) }
                        ?.let { a ->
                            {
                                panelOpen = false
                                if (!a.enterSmallWindow(session.streamWidth, session.streamHeight)) {
                                    engine.showNotice("系统没有允许小窗，请在应用信息里打开“画中画”")
                                }
                            }
                        },
                    fillScreen = { surface?.fillScreen() },
                    showWhole = { surface?.showWhole() },
                    browseFiles = { browsing = true },
                ),
                modifier = place.background(PanelStyle.Ground).pointerInput(Unit) {},
            )
        }
        AnimatedVisibility(
            visible = l.railShown && !l.dockOpen,
            modifier = Modifier.align(railEdge),
            enter = if (l.wide) slideInHorizontally(tween(200)) { it } else slideInVertically(tween(200)) { it },
            exit = if (l.wide) slideOutHorizontally(tween(200)) { it } else slideOutVertically(tween(200)) { it },
        ) {
            val works = !session.viewOnly
            val use = { action: () -> Unit ->
                {
                    tick()
                    keepRailOut()
                    action()
                }
            }
            QuickRail(
                horizontal = !l.wide,
                buttons = listOf(
                    RailButton(SessionIcons.Sliders, "操作", active = panelOpen, onClick = use {
                        if (panelOpen) closePanel() else openPanel()
                    }),
                    RailButton(SessionIcons.Keyboard, "键盘", enabled = works, onClick = use { openDock(KeyboardTab.Ime) }),
                    RailButton(SessionIcons.Desktop, "显示桌面", enabled = works, onClick = use {
                        modifiers.combo(DisplaySwitcher.showDesktopCombo(session.info.hostOs))
                    }),
                    RailButton(SessionIcons.Windows, "展示所有窗口", enabled = works, onClick = use {
                        modifiers.combo(DisplaySwitcher.allWindowsCombo(session.info.hostOs))
                    }),
                ),
                info = session.info,
                onSwitchDisplay = { along ->
                    if (prefs.hapticFeedback) haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                    keepRailOut()
                    engine.switchDisplayBySwipe(along)
                },
                modifier = Modifier
                    .then(
                        if (l.wide) Modifier.width(l.railWidth).fillMaxHeight() else Modifier.fillMaxWidth().height(l.railHeight),
                    )
                    .background(PanelStyle.Rail)
                    .pointerInput(Unit) {}
                    .padding(end = if (l.wide) l.cutoutRight else 0.dp, bottom = if (l.wide) 0.dp else l.homeStrip),
            )
        }

        // ---- The keyboard ----

        dockTab?.let { tab ->
            Box(
                Modifier
                    .align(Alignment.BottomCenter)
                    .fillMaxWidth()
                    .onSizeChanged { dockHeightPx = it.height }
                    .background(PanelStyle.Ground)
                    .pointerInput(Unit) {},
            ) {
                KeyboardDock(
                    hostOs = session.info.hostOs,
                    combos = session.combos,
                    tab = tab,
                    modifiers = modifiers,
                    upright = !l.wide,
                    shortcutsHeight = if (l.wide) l.height * 0.46f else minOf(320.dp, l.height * 0.38f),
                    onTab = openDock,
                    onKeyTouched = { tick() },
                    onClose = closeDock,
                    modifier = Modifier.padding(
                        start = l.cutoutLeft,
                        end = l.cutoutRight,
                        bottom = if (imePx > 0) with(density) { imePx.toDp() } else if (l.wide) 0.dp else l.homeStrip,
                    ),
                )
            }
        }
    }

    if (browsing) {
        RemoteFilesSheet(
            session = session,
            engine = engine,
            initialPath = browsePath,
            onPathChanged = { browsePath = it },
            onDismiss = { browsing = false },
        )
    }
}

/** Android takes shapes up to 2.39:1. */
private fun ComponentActivity.enterSmallWindow(width: Int, height: Int): Boolean = runCatching {
    val shape = if (width > 0 && height > 0) (width.toFloat() / height).coerceIn(1 / 2.35f, 2.35f) else 16 / 9f
    val params = PictureInPictureParams.Builder().setAspectRatio(Rational((shape * 1000).toInt(), 1000)).build()
    enterPictureInPictureMode(params)
}.getOrDefault(false)
