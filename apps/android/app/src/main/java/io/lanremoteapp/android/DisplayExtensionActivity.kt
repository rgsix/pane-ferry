package io.lanremoteapp.android

import android.os.Bundle
import androidx.activity.compose.setContent
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.delay

internal class DisplayExtensionActivity : SessionActivity() {
    private lateinit var input: DisplayTouchView

    private fun immersive() {
        WindowCompat.getInsetsController(window, window.decorView).apply {
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            hide(WindowInsetsCompat.Type.systemBars())
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) immersive() else if (::input.isInitialized) input.cancel()
    }

    override fun onPause() {
        if (::input.isInitialized) input.cancel()
        super.onPause()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (isFinishing) return
        immersive()
        input = DisplayTouchView(this).apply { onPointer = session::displayPointer }
        setContent {
            PaneTheme(dark = true) {
                val state by session.ui.collectAsStateWithLifecycle()
                DisplayScreen(state)
            }
        }
    }

    @Composable
    private fun DisplayScreen(state: RemoteState) {
        // Keep the user's lock across rotation, source grant changes and reconnection.
        var locked by rememberSaveable { mutableStateOf(false) }
        var toolbar by remember { mutableIntStateOf(0) }
        fun toggle(showOnly: Boolean = false) {
            toolbar = if (showOnly || toolbar == 0) toolbar + 1 else 0
        }
        LaunchedEffect(state.connected, state.extension) {
            if (state.connected) toggle(showOnly = true)
        }
        LaunchedEffect(toolbar) {
            if (toolbar != 0) {
                delay(4000)
                toolbar = 0
            }
        }
        VideoStage(session, state, Modifier.fillMaxSize()) { _, area ->
            AndroidView(factory = { input }, modifier = Modifier.fillMaxSize()) { view ->
                view.bind(state, area, locked, ::toggle)
            }
            AudioBanners(Modifier.align(Alignment.TopStart).safeDrawingPadding().padding(8.dp).widthIn(max = 360.dp))
            if (state.canTouchDisplay && !locked) {
                Box(Modifier.align(Alignment.TopCenter).statusBarsPadding().displayCutoutPadding()
                    .size(64.dp, 32.dp).clickable(role = Role.Button, onClickLabel = "显示或隐藏副屏控制栏") { toggle() },
                    contentAlignment = Alignment.Center) {
                    Box(Modifier.size(38.dp, 6.dp).background(Color(0xA6FFFFFF), CircleShape)
                        .border(1.dp, Color(0x66000000), CircleShape))
                }
            }
            if (toolbar != 0 || state.status?.startsWith("已断开") == true) {
                DisplayToolbar(state.extension, locked, lock = {
                    input.cancel()
                    locked = !locked
                    toggle(showOnly = true)
                }, leave = ::leave)
            }
        }
    }
}

@Composable
private fun BoxScope.DisplayToolbar(
    extension: DisplayExtensionState?,
    locked: Boolean,
    lock: () -> Unit,
    leave: () -> Unit,
) {
    Surface(Modifier.align(Alignment.BottomCenter).navigationBarsPadding().displayCutoutPadding().padding(12.dp),
        color = Color(0xE617292F), contentColor = Color.White, shape = RoundedCornerShape(24.dp)) {
        Row(Modifier.padding(horizontal = 8.dp, vertical = 2.dp), verticalAlignment = Alignment.CenterVertically) {
            if (extension != null) {
                Row(Modifier.weight(1f, fill = false).horizontalScroll(rememberScrollState()).padding(horizontal = 8.dp),
                    horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(extension.mode.label, style = MaterialTheme.typography.labelLarge)
                    val status = when {
                        !extension.inputEnabled -> "纯显"
                        locked -> "触控已锁定"
                        else -> "触控已开启"
                    }
                    Text(status, style = MaterialTheme.typography.labelLarge,
                        color = if (extension.inputEnabled && !locked) MaterialTheme.colorScheme.primary else Color.White)
                    if (extension.inputEnabled) {
                        FilledTonalButton(lock, contentPadding = PaddingValues(horizontal = 14.dp)) {
                            Text(if (locked) "恢复触控" else "锁定纯显")
                        }
                    }
                }
            }
            TextButton(leave) { Text("退出副屏", color = Color.White) }
        }
    }
}
