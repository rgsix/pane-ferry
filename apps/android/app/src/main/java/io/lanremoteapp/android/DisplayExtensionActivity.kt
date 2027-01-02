package io.lanremoteapp.android

import android.os.Bundle
import androidx.activity.compose.setContent
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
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
            val notice = state.notice != null || state.message != null
            // Stack a single scrollable audio row below the grab handle, never over it.
            Column(Modifier.align(Alignment.TopCenter).safeDrawingPadding().widthIn(max = 460.dp)
                .padding(horizontal = 8.dp).padding(top = if (notice) 56.dp else 6.dp),
                horizontalAlignment = Alignment.CenterHorizontally) {
                if (state.canTouchDisplay && !locked) {
                    val pullThreshold = with(LocalDensity.current) { 14.dp.toPx() }
                    Box(Modifier.size(128.dp, 52.dp).systemGestureExclusion()
                        .pointerInput(pullThreshold) {
                            var dragged = 0f
                            var revealed = false
                            detectVerticalDragGestures(
                                onDragStart = { dragged = 0f; revealed = false },
                                onDragCancel = { dragged = 0f; revealed = false },
                                onDragEnd = { dragged = 0f; revealed = false },
                            ) { change, dragAmount ->
                                change.consume()
                                dragged += dragAmount
                                if (!revealed && dragged >= pullThreshold) {
                                    revealed = true
                                    toggle(showOnly = true)
                                }
                            }
                        }
                        .clickable(role = Role.Button, onClickLabel = "显示或隐藏副屏控制栏") {
                            toggle()
                        }, contentAlignment = Alignment.TopCenter) {
                        Box(Modifier.padding(top = 6.dp).size(68.dp, 18.dp)
                            .background(FloatingNavy.copy(alpha = 0.62f), CircleShape)
                            .border(1.dp, Color(0x4DFFFFFF), CircleShape),
                            contentAlignment = Alignment.Center) {
                            Box(Modifier.size(40.dp, 4.dp).background(Color(0xE6FFFFFF), CircleShape))
                        }
                    }
                }
                AudioBanners(Modifier.heightIn(max = 56.dp))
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

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun BoxScope.DisplayToolbar(
    extension: DisplayExtensionState?,
    locked: Boolean,
    lock: () -> Unit,
    leave: () -> Unit,
) {
    Surface(Modifier.align(Alignment.BottomCenter).safeDrawingPadding().padding(12.dp).widthIn(max = 760.dp),
        color = FloatingNavy, contentColor = PaneDark.onSurface, border = FloatingBorder,
        shape = RoundedCornerShape(24.dp), shadowElevation = 5.dp) {
        FlowRow(Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterHorizontally),
            verticalArrangement = Arrangement.spacedBy(4.dp)) {
            if (extension != null) {
                val touch = extension.inputEnabled && !locked
                DisplayBadge(UiIcons.Monitor, extension.mode.label, PaneDark.primary)
                val status = when {
                    !extension.inputEnabled -> "纯显"
                    locked -> "触控已锁定"
                    else -> "触控已开启"
                }
                DisplayBadge(if (touch) UiIcons.Touch else UiIcons.Lock, status,
                    if (touch) PaneDark.online else PaneDark.onSurfaceVariant)
                if (extension.inputEnabled) {
                    FilledTonalButton(lock, contentPadding = PaddingValues(horizontal = 14.dp)) {
                        ActionLabel(if (locked) UiIcons.LockOpen else UiIcons.Lock, if (locked) "恢复触控" else "锁定纯显")
                    }
                }
            }
            TextButton(leave, colors = ButtonDefaults.textButtonColors(contentColor = PaneDark.danger)) {
                ActionLabel(UiIcons.Power, "退出副屏")
            }
        }
    }
}

@Composable
private fun DisplayBadge(icon: ImageVector, label: String, tint: Color) {
    Box(Modifier.heightIn(min = 48.dp), contentAlignment = Alignment.Center) {
        Surface(shape = CircleShape, color = tint.copy(alpha = 0.11f), contentColor = tint) {
            Row(Modifier.padding(10.dp, 7.dp), verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Icon(icon, null, Modifier.size(17.dp))
                Text(label, style = MaterialTheme.typography.labelMedium)
            }
        }
    }
}
