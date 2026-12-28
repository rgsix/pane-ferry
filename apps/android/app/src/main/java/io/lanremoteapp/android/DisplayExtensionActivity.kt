package io.lanremoteapp.android

import android.os.Bundle
import androidx.activity.compose.setContent
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.*
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.unit.dp
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.delay

internal class DisplayExtensionActivity : SessionActivity() {
    private fun immersive() {
        WindowCompat.getInsetsController(window, window.decorView).apply {
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            hide(WindowInsetsCompat.Type.systemBars())
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) immersive()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (isFinishing) return
        immersive()
        setContent {
            PaneTheme(dark = true) {
                val state by session.ui.collectAsStateWithLifecycle()
                var taps by remember { mutableIntStateOf(0) }
                LaunchedEffect(taps) {
                    if (taps > 0) {
                        delay(3500)
                        taps = 0
                    }
                }
                VideoStage(session, state, Modifier.fillMaxSize().pointerInput(Unit) {
                    detectTapGestures { taps++ }
                }) { _, _ ->
                    if (taps > 0 || state.status?.startsWith("已断开") == true) {
                        Button(::leave, Modifier.align(Alignment.BottomCenter).navigationBarsPadding().padding(24.dp),
                            colors = ButtonDefaults.buttonColors(Color(0xBB233439), Color.White)) {
                            Text("退出副屏")
                        }
                    }
                }
            }
        }
    }
}
