package com.uulan.app

import android.Manifest
import android.content.pm.PackageManager
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.onSizeChanged
import androidx.core.content.ContextCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import com.uulan.app.core.SessionEngine
import com.uulan.app.model.Appearance
import com.uulan.app.ui.MainScreen
import com.uulan.app.ui.SecondScreenSession
import com.uulan.app.ui.SessionScreen
import com.uulan.app.ui.UulanTheme
import com.uulan.app.ui.isAppearanceDark

class MainActivity : ComponentActivity() {
    private lateinit var engine: SessionEngine

    private val notificationPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { _ -> }

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        engine = SessionEngine.get(applicationContext)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            notificationPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
        }

        setContent {
            val uiState by engine.state.collectAsState()
            val inSession = uiState.session != null
            val dark = if (inSession) true else isAppearanceDark(uiState.config.ui.appearance)

            LaunchedEffect(dark) {
                val style = if (dark) {
                    SystemBarStyle.dark(Color.TRANSPARENT)
                } else {
                    SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT)
                }
                enableEdgeToEdge(statusBarStyle = style, navigationBarStyle = style)
            }

            LaunchedEffect(inSession) {
                applyImmersiveSystemBars(inSession)
            }

            val secondScreen = uiState.session?.secondScreen
            // A screen that shows something stays on.
            val keepOn = inSession && (uiState.mobilePrefs.keepScreenOn || secondScreen != null)
            LaunchedEffect(keepOn) {
                if (keepOn) {
                    window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                } else {
                    window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                }
            }

            // (Over a picture everything is dark.)
            UulanTheme(appearance = if (inSession) Appearance.Dark else uiState.config.ui.appearance) {
                Box(Modifier.fillMaxSize().onSizeChanged { engine.windowSized(it.width, it.height) }) {
                    val activeSession = uiState.session
                    if (activeSession != null && secondScreen != null) {
                        SecondScreenSession(activeSession, secondScreen, uiState.mobilePrefs, engine)
                    } else if (activeSession != null) {
                        SessionScreen(ui = uiState, session = activeSession, engine = engine)
                    } else {
                        MainScreen(
                            uiState = uiState,
                            engine = engine,
                        )
                    }
                }
            }
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus && engine.state.value.session != null) {
            applyImmersiveSystemBars(true)
        }
    }

    private fun applyImmersiveSystemBars(immersive: Boolean) {
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        if (immersive) {
            controller.systemBarsBehavior =
                WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            controller.hide(WindowInsetsCompat.Type.systemBars())
        } else {
            controller.show(WindowInsetsCompat.Type.systemBars())
        }
    }

    override fun onResume() {
        super.onResume()
        engine.onAppForeground(true)
    }

    override fun onPause() {
        // A small window (小窗) is paused too, and goes on showing the picture.
        if (!isInPictureInPictureMode) engine.onAppForeground(false)
        super.onPause()
    }

    override fun onStop() {
        engine.onAppForeground(false)
        super.onStop()
    }
}
