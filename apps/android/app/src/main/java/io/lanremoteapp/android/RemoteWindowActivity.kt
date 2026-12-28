package io.lanremoteapp.android

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.os.Build
import android.os.Bundle
import android.os.PersistableBundle
import android.view.KeyEvent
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
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

internal class RemoteWindowActivity : SessionActivity() {
    private lateinit var controls: RemoteInputView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (isFinishing) return
        controls = RemoteInputView(this, session)
        setContent {
            PaneTheme(dark = true) {
                val state by session.ui.collectAsStateWithLifecycle()
                var expanded by rememberSaveable { mutableStateOf(true) }
                var direct by rememberSaveable { mutableStateOf(session.defaultDirect) }
                var rate by rememberSaveable { mutableFloatStateOf(1f) }
                var fit by rememberSaveable { mutableStateOf(false) }
                VideoStage(session, state, Modifier.fillMaxSize().safeDrawingPadding().onPreviewKeyEvent {
                    controls.hardware(it.nativeKeyEvent)
                }) { host, area ->
                    val canResize = state.current?.role !in listOf("desktop", "session")
                    val target by rememberUpdatedState(state.video)
                    // Acknowledged geometry does not itself trigger a resize request.
                    LaunchedEffect(host, state.selected, fit, state.epoch, state.connected, canResize, state.video != null) {
                        if (fit && canResize && state.connected && host.width > 1 && host.height > 1) {
                            delay(220)
                            target?.let { session.configure(it, host.constrained()) }
                        }
                    }
                    AndroidView(factory = { controls }, modifier = Modifier.fillMaxSize()) {
                        it.bind(state, area, direct, rate)
                    }
                    Surface(Modifier.align(Alignment.BottomEnd).padding(8.dp).widthIn(max = 760.dp),
                        shape = RoundedCornerShape(22.dp), color = Color(0xEB17292F), contentColor = Color.White) {
                        if (!expanded) {
                            TextButton({ expanded = true }) { Text("操控") }
                        } else {
                            Column(Modifier.padding(horizontal = 4.dp)) {
                                Row(verticalAlignment = Alignment.CenterVertically) {
                                    TextButton({ expanded = false }) { Text("收起") }
                                    Row(Modifier.weight(1f).horizontalScroll(rememberScrollState()),
                                        verticalAlignment = Alignment.CenterVertically) {
                                        FilledTonalButton({ direct = !direct }) { Text(if (direct) "直触" else "触控板") }
                                        TextButton(controls::keyboard, enabled = state.canInput) { Text("键盘") }
                                        WindowPicker(state) { id ->
                                            controls.releaseInput()
                                            session.select(id)
                                        }
                                        if (!direct) Sensitivity(rate) { rate = it }
                                        if (canResize) FilterChip(fit, { fit = !fit },
                                            { Text(if (fit) "适配本机屏幕" else "保持源尺寸") })
                                    }
                                    TextButton(::leave) { Text("断开", color = MaterialTheme.colorScheme.error) }
                                }
                                Row(Modifier.horizontalScroll(rememberScrollState()),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                                    modifiers.forEach { (name, code) ->
                                        FilterChip(code in controls.sticky, { controls.toggle(code) },
                                            { Text(name) }, enabled = state.canInput)
                                    }
                                    shortcuts.forEach { (name, code) ->
                                        TextButton({ controls.tap(code) }, enabled = state.canInput,
                                            contentPadding = PaddingValues(horizontal = 10.dp)) { Text(name) }
                                    }
                                    ClipboardButtons(state)
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    @Composable
    private fun ClipboardButtons(state: RemoteState) {
        var copying by remember { mutableStateOf(false) }
        val scope = rememberCoroutineScope()
        if (state.connected && state.remoteOnly) {
            Text("仅限远端剪贴板", style = MaterialTheme.typography.labelMedium)
        }
        TextButton({
            scope.launch {
                copying = true
                try {
                    val clipboard = getSystemService(ClipboardManager::class.java) ?: return@launch
                    val before = clipboard.primaryClipDescription?.timestamp
                    session.copy { text ->
                        if (!hasWindowFocus() || before != clipboard.primaryClipDescription?.timestamp) return@copy
                        val clip = ClipData.newPlainText("窗渡 PaneFerry", text)
                        if (Build.VERSION.SDK_INT >= 33) {
                            clip.description.extras = PersistableBundle().apply {
                                putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true)
                            }
                        }
                        clipboard.setPrimaryClip(clip)
                        session.notice("已复制到本机")
                    }
                } catch (_: SecurityException) {
                    session.notice("无法访问本机剪贴板")
                } finally {
                    copying = false
                }
            }
        }, enabled = state.canCopy && !copying) { Text(if (copying) "复制中…" else "复制") }
        TextButton({
            session.paste {
                try {
                    val clip = getSystemService(ClipboardManager::class.java)?.primaryClip
                    clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text?.toString()
                } catch (_: SecurityException) {
                    null
                }
            }
        }, enabled = state.canCopy) { Text("粘贴") }
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent) =
        (::controls.isInitialized && controls.hardware(event)) || super.onKeyDown(keyCode, event)

    override fun onKeyUp(keyCode: Int, event: KeyEvent) =
        (::controls.isInitialized && controls.hardware(event)) || super.onKeyUp(keyCode, event)

    override fun onPause() {
        if (::controls.isInitialized) controls.releaseInput()
        super.onPause()
    }
}

@Composable
private fun Sensitivity(rate: Float, set: (Float) -> Unit) {
    var show by remember { mutableStateOf(false) }
    Box {
        TextButton({ show = true }) { Text("灵敏度 ${rate}×") }
        DropdownMenu(show, { show = false }) {
            listOf(0.5f, 0.75f, 1f, 1.5f, 2f, 2.5f).forEach { value ->
                DropdownMenuItem(text = { Text("${value}×") }, onClick = { set(value); show = false })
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
