package io.lanremoteapp.android

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.pm.ActivityInfo
import android.os.Build
import android.os.Bundle
import android.os.PersistableBundle
import android.view.KeyEvent
import androidx.activity.compose.setContent
import androidx.compose.foundation.background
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
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

internal class RemoteWindowActivity : SessionActivity() {
    private lateinit var controls: RemoteInputView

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
        controls = RemoteInputView(this, session)
        setContent {
            PaneTheme(dark = true) {
                val state by session.ui.collectAsStateWithLifecycle()
                RemoteScreen(state)
            }
        }
    }

    @Composable
    private fun RemoteScreen(state: RemoteState) {
        var direct by rememberSaveable { mutableStateOf(session.defaultDirect) }
        var rate by rememberSaveable { mutableFloatStateOf(1f) }
        var fit by rememberSaveable { mutableStateOf(false) }
        var transform by remember(state.epoch, state.video) { mutableStateOf(ZoomState()) }
        val canResize = state.current?.role !in listOf("desktop", "session")
        VideoStage(session, state, Modifier.fillMaxSize().displayCutoutPadding().imePadding().onPreviewKeyEvent {
            controls.hardware(it.nativeKeyEvent)
        }, transform) { host, area ->
            val target by rememberUpdatedState(state.video)
            // Pinching only changes the local viewport. Only explicit fit follows host size changes.
            LaunchedEffect(host, state.selected, fit, state.epoch, state.connected, canResize, state.video != null) {
                if (fit && canResize && state.connected && host.width > 1 && host.height > 1) {
                    delay(220)
                    target?.let { session.configure(it, host.constrained()) }
                }
            }
            AndroidView(factory = { controls }, modifier = Modifier.fillMaxSize()) { view ->
                view.bind(state, area, direct, rate) { transform = it }
            }
            FloatingControls(state, transform.zoom > 1.05f, { transform = ZoomState() },
                mode = { FilterChip(direct, { direct = !direct }, { Text(if (direct) "直触" else "触控板") }) },
                preferences = {
                    if (!direct) Sensitivity(rate) { rate = it }
                    if (canResize) FilterChip(fit, { fit = !fit }, { Text("适配本机屏幕") })
                })
        }
    }

    @Composable
    private fun BoxScope.FloatingControls(
        state: RemoteState,
        zoomed: Boolean,
        resetZoom: () -> Unit,
        mode: @Composable () -> Unit,
        preferences: @Composable () -> Unit,
    ) {
        var expanded by rememberSaveable { mutableStateOf(false) }
        var more by rememberSaveable { mutableStateOf(false) }
        var landscape by remember { mutableStateOf(requestedOrientation == ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE) }
        Surface(Modifier.align(Alignment.BottomEnd).padding(8.dp).widthIn(max = 760.dp),
            shape = RoundedCornerShape(24.dp), color = if (expanded) Color(0xEB17292F) else Color(0xB517292F),
            contentColor = Color.White) {
            if (!expanded) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    TextButton({ expanded = true }, contentPadding = PaddingValues(horizontal = 14.dp)) {
                        val status = if (state.canInput) Color(0xFF69E1BE) else Color(0xFFFFC470)
                        Box(Modifier.size(7.dp).background(status, CircleShape))
                        Spacer(Modifier.width(7.dp))
                        Text("操控", color = Color.White)
                    }
                    if (zoomed) FilledTonalButton(resetZoom, Modifier.padding(end = 5.dp).width(48.dp),
                        contentPadding = PaddingValues(0.dp)) { Text("1×") }
                }
            } else {
                Column(Modifier.padding(horizontal = 4.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        TextButton({ expanded = false; more = false }) { Text("收起") }
                        Row(Modifier.weight(1f).horizontalScroll(rememberScrollState()),
                            verticalAlignment = Alignment.CenterVertically) {
                            mode()
                            TextButton({
                                landscape = !landscape
                                requestedOrientation = if (landscape) ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                                    else ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
                            }) { Text(if (landscape) "竖屏" else "横屏") }
                            TextButton(controls::keyboard, enabled = state.canInput) { Text("键盘") }
                            if (zoomed) TextButton(resetZoom) { Text("复位缩放") }
                            WindowPicker(state) { id ->
                                controls.releaseInput()
                                session.select(id)
                            }
                            FilterChip(more, { more = !more }, { Text("键鼠/剪贴板") })
                        }
                        TextButton(::leave) { Text("断开", color = MaterialTheme.colorScheme.error) }
                    }
                    if (more) {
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
                            preferences()
                            ClipboardButtons(state)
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
                    session.copy({ clipboard.primaryClipDescription?.timestamp }) { text ->
                        if (!hasWindowFocus()) return@copy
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
