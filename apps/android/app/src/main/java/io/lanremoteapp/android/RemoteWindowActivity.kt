package io.lanremoteapp.android

import android.os.Bundle
import androidx.activity.compose.setContent
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.delay

internal class RemoteWindowActivity : SessionActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (isFinishing) return
        setContent {
            PaneTheme(dark = true) {
                val state by session.ui.collectAsStateWithLifecycle()
                var expanded by rememberSaveable { mutableStateOf(true) }
                var fit by rememberSaveable { mutableStateOf(false) }
                VideoStage(session, state, Modifier.fillMaxSize().safeDrawingPadding()) { host, _ ->
                    val canResize = state.current?.role !in listOf("desktop", "session")
                    val target by rememberUpdatedState(state.video)
                    LaunchedEffect(host, state.selected, fit, state.epoch, state.connected, canResize) {
                        if (fit && canResize && state.connected && host.width > 1 && host.height > 1) {
                            delay(220)
                            target?.let { session.configure(it, host.constrained()) }
                        }
                    }
                    Surface(Modifier.align(Alignment.BottomEnd).padding(8.dp), shape = RoundedCornerShape(22.dp),
                        color = Color(0xE6223035), contentColor = Color.White) {
                        Column(Modifier.padding(horizontal = 6.dp)) {
                            Row(Modifier.horizontalScroll(rememberScrollState()),
                                verticalAlignment = Alignment.CenterVertically) {
                                TextButton({ expanded = !expanded }) { Text(if (expanded) "收起" else "操控") }
                                if (expanded) {
                                    WindowPicker(state, session::select)
                                    if (canResize) FilterChip(fit, { fit = !fit },
                                        { Text(if (fit) "适配本机屏幕" else "保持源尺寸") })
                                    TextButton(::leave) { Text("断开", color = MaterialTheme.colorScheme.error) }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun WindowPicker(state: RemoteState, select: (Long) -> Unit) {
    if (state.windows.size < 2 && state.current?.visible != false) return
    var show by remember { mutableStateOf(false) }
    Box {
        TextButton({ show = true }) { Text("窗口 · ${state.windows.size}") }
        DropdownMenu(show, { show = false }) {
            state.windows.forEach { window ->
                DropdownMenuItem(onClick = { show = false; select(window.id) },
                    text = {
                        val prefix = if (!window.visible) "恢复 · " else if (state.selected == window.id) "✓ " else ""
                        Text(prefix + window.title, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    })
            }
        }
    }
}
