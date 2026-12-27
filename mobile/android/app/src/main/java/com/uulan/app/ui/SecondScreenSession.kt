package com.uulan.app.ui

import android.content.pm.ActivityInfo
import android.os.SystemClock
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalActivity
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsIgnoringVisibility
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import com.uulan.app.core.ActiveSessionState
import com.uulan.app.core.SessionEngine
import com.uulan.app.core.UulanNative
import com.uulan.app.model.CodecPref
import com.uulan.app.model.FPS_CHOICES
import com.uulan.app.model.MobileControlPrefs
import com.uulan.app.model.Quality
import com.uulan.app.model.SecondScreenState
import com.uulan.app.model.StreamSettings
import com.uulan.app.model.TouchMode
import kotlinx.coroutines.delay
import top.yukonga.miuix.kmp.basic.Text

private const val ENTRANCE_MS = 7_000L
private const val RAIL_OUT_MS = 5_000L
private const val BACK_AGAIN_MS = 2_000L

private enum class ScreenPage(val title: String) { Place("位置"), Settings("设置"), Picture("画质") }

/**
 * This phone as the computer's second screen (副屏): only the picture, all of the time. A tap brings
 * the rail out and puts it away, as over a video; with touches going to the computer a small tab on
 * the edge does. Nothing here explains: the rail says how things are (触控已关), the arrangement is
 * drawn, and an arrow marks the edge the pointer comes in by. (The iPhone's twin: SecondScreenView.)
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun SecondScreenSession(session: ActiveSessionState, screen: SecondScreenState, prefs: MobileControlPrefs, engine: SessionEngine) {
    val inputOn = session.settings.secondScreenInput
    val density = LocalDensity.current
    val haptic = LocalHapticFeedback.current
    val activity = LocalActivity.current

    // The panel beside the rail: 位置 or 设置, and what 设置 goes on to. Empty: closed.
    var path by remember { mutableStateOf(emptyList<ScreenPage>()) }
    var railOut by remember { mutableStateOf(false) }
    var railUses by remember { mutableIntStateOf(0) }
    var tappedAt by remember { mutableLongStateOf(0L) }
    var backAt by remember { mutableLongStateOf(0L) }
    var entering by remember { mutableStateOf(false) }

    val keepRailOut = {
        railOut = true
        railUses += 1
    }
    val closePanel = {
        path = emptyList()
        keepRailOut()
    }
    val tapped = {
        val now = SystemClock.uptimeMillis()
        // Two fingers are one tap.
        if (now - tappedAt > 300) if (railOut) railOut = false else keepRailOut()
        tappedAt = now
    }
    // Out for a few seconds after each use, longer while the panel is open.
    LaunchedEffect(railUses, path.isEmpty()) {
        if (path.isNotEmpty() || !railOut) return@LaunchedEffect
        delay(RAIL_OUT_MS)
        railOut = false
    }
    // Once the computer has the screen, and each time it was moved.
    LaunchedEffect(screen.words != null, screen.side) {
        if (screen.words == null) return@LaunchedEffect
        entering = true
        delay(ENTRANCE_MS)
        entering = false
    }
    DisposableEffect(screen.portrait) {
        activity?.requestedOrientation =
            if (screen.portrait) ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT else ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
        onDispose { activity?.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED }
    }
    BackHandler {
        val now = SystemClock.uptimeMillis()
        when {
            path.isNotEmpty() -> if (path.size > 1) path = path.dropLast(1) else closePanel()
            backAt != 0L && now - backAt < BACK_AGAIN_MS -> engine.disconnect()
            else -> {
                backAt = now
                keepRailOut()
                engine.showNotice("再返回一次结束副屏")
            }
        }
    }

    BoxWithConstraints(Modifier.fillMaxSize().background(Color.Black)) {
        val wide = maxWidth > maxHeight
        val cutout = WindowInsets.displayCutout
        val cutoutRight = with(density) { cutout.getRight(density, LocalLayoutDirection.current).toDp() }
        val cutoutTop = with(density) { cutout.getTop(density).toDp() }
        val homeStrip = with(density) { minOf(WindowInsets.navigationBarsIgnoringVisibility.getBottom(density).toDp(), 24.dp) }
        val railWidth = 76.dp + cutoutRight
        val railHeight = 60.dp + homeStrip
        val panelWidth = minOf(340.dp, maxOf(300.dp, maxWidth * 0.36f), maxWidth - railWidth)
        val panelHeight = minOf(maxHeight * 0.5f, 440.dp)
        val railEdge = if (wide) Alignment.CenterEnd else Alignment.BottomCenter
        val panelOpen = path.isNotEmpty()

        // Beside the camera, as the monitor was made (SessionEngine.ownScreen).
        Box(Modifier.fillMaxSize().windowInsetsPadding(cutout)) {
            AndroidView(
                modifier = Modifier.fillMaxSize(),
                factory = { ctx -> SessionSurfaceView(ctx, engine) },
                update = { view ->
                    view.attachDecoder(engine.videoDecoder)
                    view.inputOn = inputOn
                    view.onHandsOff = tapped
                    view.updateSessionProps(
                        pictureWidth = session.streamWidth,
                        pictureHeight = session.streamHeight,
                        fps = session.info.fps,
                        // What is touched is what is meant: the picture is a screen here, not a view of one.
                        touchMode = TouchMode.Direct,
                        sensitivity = prefs.sensitivity,
                        naturalScroll = prefs.naturalScroll,
                        haptic = prefs.hapticFeedback,
                        gameMode = false,
                        viewOnly = false,
                        showMouseButtons = false,
                        cursorInVideo = session.info.cursorInVideo,
                        hostIsMac = session.info.hostOs == UulanNative.OS_MAC,
                        swapCtrlCmd = session.settings.swapCtrlCmd,
                        coveredBottomPx = 0,
                    )
                },
            )
            EntranceMark(entering && !panelOpen, screen.words?.enter.orEmpty(), screen.side)
        }

        session.notice?.takeIf { it.isNotBlank() }?.let {
            Notice(it, top = maxOf(cutoutTop, 12.dp) + 8.dp, coveredRight = if (wide && panelOpen) railWidth + panelWidth else 0.dp)
        }

        if (panelOpen) {
            // A tap beside the panel puts it away, and only that.
            Box(Modifier.fillMaxSize().pointerInput(Unit) { detectTapGestures { closePanel() } })
        }
        val railShown = railOut || panelOpen
        if (!railShown && inputOn) {
            // Touches go to the computer: they can't bring the rail out.
            QuickRailHandle(
                horizontal = !wide,
                onExpand = keepRailOut,
                modifier = Modifier.align(railEdge)
                    .padding(end = if (wide) cutoutRight else 0.dp, bottom = if (wide) 0.dp else 6.dp),
            )
        }
        AnimatedVisibility(
            visible = panelOpen,
            modifier = Modifier.align(railEdge),
            enter = fadeIn(tween(180)) + if (wide) slideInHorizontally(tween(220)) { it / 3 } else slideInVertically(tween(220)) { it / 3 },
            exit = fadeOut(tween(150)) + if (wide) slideOutHorizontally(tween(180)) { it / 3 } else slideOutVertically(tween(180)) { it / 3 },
        ) {
            // (Its page stays there while it goes away.)
            var shown by remember { mutableStateOf(path) }
            if (panelOpen) shown = path
            ScreenPanel(
                path = shown,
                session = session,
                screen = screen,
                engine = engine,
                go = { path = path + it },
                back = { path = path.dropLast(1) },
                onPlaced = {
                    // The arrow then shows the new way in.
                    path = emptyList()
                    railOut = false
                },
                modifier = (
                    if (wide) {
                        Modifier.padding(end = railWidth).width(panelWidth).fillMaxHeight()
                    } else {
                        Modifier.padding(bottom = railHeight).fillMaxWidth().height(panelHeight)
                            .clip(RoundedCornerShape(topStart = 18.dp, topEnd = 18.dp))
                    }
                    ).background(PanelStyle.Ground).pointerInput(Unit) {},
            )
        }
        AnimatedVisibility(
            visible = railShown,
            modifier = Modifier.align(railEdge),
            enter = if (wide) slideInHorizontally(tween(200)) { it } else slideInVertically(tween(200)) { it },
            exit = if (wide) slideOutHorizontally(tween(200)) { it } else slideOutVertically(tween(200)) { it },
        ) {
            val use = { action: () -> Unit ->
                {
                    if (prefs.hapticFeedback) haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                    keepRailOut()
                    action()
                }
            }
            val page = { p: ScreenPage -> use { path = if (path.firstOrNull() == p) emptyList() else listOf(p) } }
            QuickRail(
                horizontal = !wide,
                buttons = listOfNotNull(
                    RailButton(
                        SessionIcons.Touch, if (inputOn) "触控已开" else "触控已关", active = inputOn,
                        onClick = use { engine.setScreenInput(!inputOn) },
                    ),
                    RailButton(
                        SessionIcons.Beside, "位置", active = path.firstOrNull() == ScreenPage.Place, onClick = page(ScreenPage.Place),
                    ).takeIf { screen.side != 0 },
                    RailButton(
                        SessionIcons.Sliders, "设置", active = path.firstOrNull() == ScreenPage.Settings, onClick = page(ScreenPage.Settings),
                    ),
                    RailButton(SessionIcons.Power, "结束", tint = PanelStyle.Danger, onClick = use { engine.disconnect() }),
                ),
                // (No other display to swipe to: this phone is one.)
                info = session.info.copy(displays = emptyList()),
                onSwitchDisplay = {},
                modifier = Modifier
                    .then(if (wide) Modifier.width(railWidth).fillMaxHeight() else Modifier.fillMaxWidth().height(railHeight))
                    .background(PanelStyle.Rail)
                    .pointerInput(Unit) {}
                    .padding(end = if (wide) cutoutRight else 0.dp, bottom = if (wide) 0.dp else homeStrip),
            )
        }
    }
}

/** At the edge the computer's pointer comes in by: an arrow that goes its way. [side]: where this
 *  screen is, seen from the computer's (second_screen::Side::code); 0: it is the only one. */
@Composable
private fun BoxScope.EntranceMark(visible: Boolean, text: String, side: Int) {
    val at = when (side) {
        1 -> Alignment.CenterStart
        2 -> Alignment.CenterEnd
        4 -> Alignment.TopCenter
        else -> Alignment.BottomCenter
    }
    AnimatedVisibility(visible, Modifier.align(at).padding(10.dp), enter = fadeIn(tween(250)), exit = fadeOut(tween(250))) {
        val by by rememberInfiniteTransition(label = "arrow")
            .animateFloat(-5f, 3f, infiniteRepeatable(tween(600), RepeatMode.Reverse), label = "arrow")
        val arrow: @Composable () -> Unit = {
            val (turn, dx, dy) = when (side) {
                1 -> Triple(0f, 1, 0)
                2 -> Triple(180f, -1, 0)
                4 -> Triple(90f, 0, 1)
                else -> Triple(270f, 0, -1)
            }
            SessionIcon(SessionIcons.Arrow, PanelStyle.AccentText, 28.dp, Modifier.offset { androidx.compose.ui.unit.IntOffset((dx * by * density).toInt(), (dy * by * density).toInt()) }.rotate(turn))
        }
        val words: @Composable () -> Unit = {
            Text(text, color = Color.White, fontSize = 16.sp, fontWeight = FontWeight.Medium)
        }
        val ground = Modifier.clip(RoundedCornerShape(14.dp)).background(Color(0xD6000000)).padding(horizontal = 18.dp, vertical = 12.dp)
        if (side == 1 || side == 2) {
            Row(ground, Arrangement.spacedBy(12.dp), Alignment.CenterVertically) {
                if (side == 1) arrow()
                words()
                if (side == 2) arrow()
            }
        } else {
            Column(ground, Arrangement.spacedBy(6.dp), Alignment.CenterHorizontally) {
                if (side == 4) arrow()
                words()
                if (side == 3) arrow()
            }
        }
    }
}

@Composable
private fun ScreenPanel(
    path: List<ScreenPage>,
    session: ActiveSessionState,
    screen: SecondScreenState,
    engine: SessionEngine,
    go: (ScreenPage) -> Unit,
    back: () -> Unit,
    onPlaced: () -> Unit,
    modifier: Modifier,
) {
    AnimatedContent(
        targetState = path,
        transitionSpec = {
            val from = if (targetState.size >= initialState.size) 1 else -1
            (slideInHorizontally(tween(200)) { it * from } + fadeIn(tween(200))) togetherWith fadeOut(tween(120))
        },
        label = "panel page",
        modifier = modifier.clipToBounds(),
    ) { shown ->
        val page = shown.lastOrNull() ?: return@AnimatedContent
        Column(Modifier.fillMaxSize()) {
            PanelHeader(page.title, back.takeIf { shown.size > 1 })
            Column(
                Modifier.weight(1f).fillMaxWidth().verticalScroll(rememberScrollState())
                    .padding(start = 12.dp, end = 12.dp, bottom = 14.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                when (page) {
                    ScreenPage.Place -> PlacePicture(
                        host = session.info.hostName.ifBlank { session.host },
                        sides = engine.secondScreenLabels.sides,
                        current = screen.side,
                    ) {
                        engine.moveSecondScreen(it)
                        onPlaced()
                    }
                    ScreenPage.Settings -> SettingsPage(session, screen, engine) { go(ScreenPage.Picture) }
                    ScreenPage.Picture -> PicturePage(session, engine)
                }
            }
        }
    }
}

@Composable
private fun SettingsPage(session: ActiveSessionState, screen: SecondScreenState, engine: SessionEngine, onPicture: () -> Unit) {
    val settings = session.settings
    val ready = !session.reconnecting
    PanelHeading("文字大小")
    PanelSegments(engine.secondScreenLabels.textSizes.map { Segment(it.first, it.second) }, settings.secondScreenText, ready) {
        if (it != settings.secondScreenText) {
            engine.reconnectWith(
                newSettings = settings.copy(secondScreenText = it), pendingNotice = "正在调整文字大小…", doneNotice = "已调整文字大小",
            )
        }
    }
    PanelCard {
        PanelRow("旋转屏幕", goesOn = false, enabled = ready) {
            engine.reconnectWith(newPortrait = !screen.portrait, pendingNotice = "正在换方向…", doneNotice = "已换方向")
        }
        PanelRow(ScreenPage.Picture.title, "${settings.fps}帧", onClick = onPicture)
    }
}

@Composable
private fun PicturePage(session: ActiveSessionState, engine: SessionEngine) {
    val settings = session.settings
    val ready = !session.reconnecting
    fun change(next: StreamSettings) {
        if (next != settings) engine.reconnectWith(newSettings = next)
    }
    PanelHeading("帧率")
    PanelSegments(FPS_CHOICES.map { Segment(it, "${it}帧") }, settings.fps, ready) { change(settings.copy(fps = it)) }
    PanelHeading("画质")
    PanelSegments(
        Quality.entries.filter { it != Quality.Custom || settings.quality == it }.map { Segment(it, it.label) }, settings.quality, ready,
    ) { change(settings.copy(quality = it)) }
    PanelHeading("编码")
    PanelSegments(CodecPref.entries.map { Segment(it, it.label) }, settings.codec, ready) { change(settings.copy(codec = it)) }
    if (engine.state.value.codecSummary?.hevc444Available == true && settings.codec != CodecPref.H264) {
        PanelCard {
            PanelToggle("4:4:4 清晰文字", settings.chroma444, enabled = ready) { change(settings.copy(chroma444 = !settings.chroma444)) }
        }
    }
    PanelNote(session.stats.formatLine(), Modifier.padding(horizontal = 4.dp))
}

/** The computer's own screen in the middle, the one with the keyboard; this one beside it. A tap on
 *  an empty place moves it there. */
@Composable
private fun PlacePicture(host: String, sides: List<Pair<Int, String>>, current: Int, onPick: (Int) -> Unit) {
    val shape = RoundedCornerShape(8.dp)
    val spot: @Composable (Int) -> Unit = { code ->
        val here = code == current
        val label = sides.firstOrNull { it.first == code }?.second.orEmpty()
        Box(
            Modifier.size(80.dp, 52.dp).clip(shape)
                .background(if (here) PanelStyle.Accent else Color(0x08FFFFFF))
                .drawBehind {
                    if (!here) {
                        drawRoundRect(
                            Color(0x66FFFFFF),
                            cornerRadius = CornerRadius(8.dp.toPx()),
                            style = Stroke(1.5.dp.toPx(), pathEffect = PathEffect.dashPathEffect(floatArrayOf(4.dp.toPx(), 3.dp.toPx()))),
                        )
                    }
                }
                .clickable(enabled = !here, role = Role.Button) { onPick(code) }
                .semantics { contentDescription = if (here) "这块屏在$label" else "放到$label" },
            contentAlignment = Alignment.Center,
        ) {
            if (here) Text("这块屏", color = Color.White, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
        }
    }
    Column(
        Modifier.fillMaxWidth().padding(top = 8.dp),
        verticalArrangement = Arrangement.spacedBy(5.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        spot(3)
        Row(horizontalArrangement = Arrangement.spacedBy(5.dp), verticalAlignment = Alignment.CenterVertically) {
            spot(2)
            Column(
                Modifier.size(100.dp, 64.dp).clip(shape).background(PanelStyle.Card).border(1.dp, Color(0x73FFFFFF), shape)
                    .padding(horizontal = 6.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp, Alignment.CenterVertically),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Text(
                    host, color = Color.White, fontSize = 12.sp, fontWeight = FontWeight.Medium,
                    maxLines = 1, overflow = TextOverflow.Ellipsis,
                )
                SessionIcon(SessionIcons.Keyboard, PanelStyle.Secondary, 18.dp)
            }
            spot(1)
        }
        spot(4)
    }
}
