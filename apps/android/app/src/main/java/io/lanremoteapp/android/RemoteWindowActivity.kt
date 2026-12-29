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
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.compose.currentStateAsState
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
        if (state.ended) {
            // Removing the video and input views also cancels drags, flings and held keys.
            LaunchedEffect(Unit) {
                WindowCompat.getInsetsController(window, window.decorView).hide(WindowInsetsCompat.Type.ime())
            }
            Surface(Modifier.fillMaxSize()) {
                Column(Modifier.safeDrawingPadding().padding(24.dp), horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(16.dp, Alignment.CenterVertically)) {
                    Text(state.status.orEmpty(), style = MaterialTheme.typography.titleMedium)
                    AudioBanners()
                    Button(::leave) { Text("返回工作台") }
                }
            }
            return
        }
        var gesture by remember { mutableStateOf(session.gestureMode) }
        var expanded by rememberSaveable { mutableStateOf(false) }
        val toggle = { expanded = !expanded }
        var rate by rememberSaveable { mutableFloatStateOf(1f) }
        var transform by remember(state.epoch, state.video) { mutableStateOf(ZoomState()) }
        val density = LocalDensity.current
        val ime = WindowInsets.ime
        var host by remember { mutableStateOf<Dimensions?>(null) }
        val viewport = host?.let { AdaptiveViewport(it, density.density) }
        val id = state.adaptiveId
        val lifecycleState by lifecycle.currentStateAsState()
        val ready = lifecycleState == Lifecycle.State.RESUMED && state.authorization == null
        // Only the phone's stable layout drives automatic requests. Neither the remote geometry
        // revision nor local magnification is a reason to resize again.
        val follow = ready && id != null && state.adaptive.canResize(id)
        LaunchedEffect(viewport, state.current?.lifetime, state.epoch, follow) {
            if (follow && viewport != null) {
                delay(300)
                session.adapt(state, viewport, AdaptiveAction.Follow)
            }
        }
        val change: (AdaptiveAction) -> Unit = { action ->
            if (ready && id != null && viewport != null) {
                controls.releaseInput()
                session.adapt(state, viewport, action)
            }
        }
        VideoStage(session, state, Modifier.fillMaxSize().displayCutoutPadding()
            .onSizeChanged { host = stableHost(host, Dimensions(it.width, it.height), ime.getBottom(density) > 0) }
            .imePadding().onPreviewKeyEvent { controls.hardware(it.nativeKeyEvent) }, transform) { _, area ->
            AndroidView(factory = { controls }, modifier = Modifier.fillMaxSize()) { view ->
                view.bind(state, area, gesture, rate, toggle) { transform = it }
            }
            if (id != null) key(state.current?.lifetime) { AdaptiveHint(state.adaptive.states[id], ready, change) }
            AudioBanners(Modifier.align(Alignment.BottomStart).padding(8.dp).widthIn(max = 380.dp),
                exceptPeer = session.windowPeer?.id?.takeIf { state.systemAudio })
            FloatingControls(state, expanded, toggle, transform.zoom > 1.05f, { transform = ZoomState() },
                mode = {
                    GestureMenu(gesture) {
                        controls.releaseInput()
                        gesture = it
                        session.gestureMode = it
                    }
                },
                layout = { if (id != null && viewport != null) LayoutMenu(state.adaptive, id, ready, change) },
                preferences = { if (gesture == GestureMode.TRACKPAD) Sensitivity(rate) { rate = it } })
        }
    }

    @Composable
    private fun BoxScope.FloatingControls(
        state: RemoteState,
        expanded: Boolean,
        toggle: () -> Unit,
        zoomed: Boolean,
        resetZoom: () -> Unit,
        mode: @Composable () -> Unit,
        layout: @Composable () -> Unit,
        preferences: @Composable () -> Unit,
    ) {
        var landscape by remember { mutableStateOf(requestedOrientation == ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE) }
        val top = if (state.message == null && state.notice == null) 8.dp else 64.dp
        Surface(Modifier.align(Alignment.TopEnd).padding(top = top, end = 8.dp, start = 8.dp).widthIn(max = 760.dp),
            shape = RoundedCornerShape(24.dp), color = if (expanded) Color(0xEB17292F) else Color(0xB517292F),
            contentColor = Color.White) {
            if (!expanded) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    TextButton(toggle, contentPadding = PaddingValues(horizontal = 14.dp)) {
                        val status = if (state.canInput) Color(0xFF69E1BE) else Color(0xFFFFC470)
                        Box(Modifier.size(7.dp).background(status, CircleShape))
                        Spacer(Modifier.width(7.dp))
                        state.isolationBadge?.let {
                            IsolationBadge(it)
                            Spacer(Modifier.width(7.dp))
                        }
                        Text("操控", color = Color.White)
                    }
                    session.windowPeer?.let { ComputerAudioButton(it, state.systemAudio) }
                    if (zoomed) FilledTonalButton(resetZoom, Modifier.padding(end = 5.dp).width(48.dp),
                        contentPadding = PaddingValues(0.dp)) { Text("1×") }
                }
            } else {
                var more by rememberSaveable { mutableStateOf(false) }
                Column(Modifier.padding(horizontal = 4.dp)) {
                    state.isolationBadge?.let { label ->
                        Row(Modifier.fillMaxWidth().padding(start = 10.dp, end = 4.dp, top = 4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            IsolationBadge(label)
                            if (state.showActivation) {
                                Text("菜单、输入法或复制无响应时，可临时切到 Mac 前台。",
                                    Modifier.weight(1f), style = MaterialTheme.typography.bodySmall)
                                FilledTonalButton({ session.activate(state) }, enabled = state.canInput,
                                    contentPadding = PaddingValues(horizontal = 12.dp)) {
                                    Text("临时激活")
                                }
                            }
                        }
                    }
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        TextButton(toggle) { Text("收起") }
                        session.windowPeer?.let { ComputerAudioButton(it, state.systemAudio) }
                        Row(Modifier.weight(1f).horizontalScroll(rememberScrollState()),
                            verticalAlignment = Alignment.CenterVertically) {
                            mode()
                            layout()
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

    override fun leave() {
        if (::controls.isInitialized) controls.releaseInput()
        super.leave()
    }

    override fun onPause() {
        if (::controls.isInitialized) controls.releaseInput()
        super.onPause()
    }
}

@Composable
private fun GestureMenu(gesture: GestureMode, select: (GestureMode) -> Unit) {
    var show by remember { mutableStateOf(false) }
    Box {
        FilterChip(show, { show = true }, { Text(gesture.label) })
        DropdownMenu(show, { show = false }) {
            GestureMode.entries.forEach { mode ->
                DropdownMenuItem(text = { Text(if (mode == gesture) "✓ ${mode.label}" else mode.label) },
                    onClick = {
                        show = false
                        if (mode != gesture) select(mode)
                    })
            }
        }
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

@Composable
private fun LayoutMenu(layout: AdaptiveWindows, id: Long, ready: Boolean, change: (AdaptiveAction) -> Unit) {
    var show by remember(id) { mutableStateOf(false) }
    val adaptive = layout.enabledFor(id)
    val status = layout.states[id]
    val label = when {
        !adaptive -> "保持原尺寸"
        status == AdaptiveStatus.PAUSED -> "自适应已暂停"
        status == AdaptiveStatus.FULLSCREEN -> "原生全屏"
        else -> "手机自适应 · ${layout.preset.percent}%"
    }
    fun choose(action: AdaptiveAction) {
        show = false
        change(action)
    }
    Box {
        TextButton({ show = true }, enabled = ready) { Text(label) }
        DropdownMenu(show, { show = false }) {
            DropdownMenuItem(text = { Text(if (adaptive) "✓ 手机自适应" else "手机自适应") },
                enabled = !adaptive, onClick = { choose(AdaptiveAction.Enable) })
            DropdownMenuItem(text = { Text(if (adaptive) "保持原尺寸" else "✓ 保持原尺寸") },
                enabled = adaptive, onClick = { choose(AdaptiveAction.Restore) })
            if (adaptive) {
                HorizontalDivider()
                if (layout.canResize(id)) {
                    Text("视野密度", Modifier.padding(16.dp, 8.dp), style = MaterialTheme.typography.labelMedium)
                    FieldDensity.entries.forEach { preset ->
                        val selected = preset == layout.preset
                        DropdownMenuItem(text = {
                            Text((if (selected) "✓ " else "") + "${preset.percent}% · ${preset.label}")
                        }, enabled = !selected, onClick = { choose(AdaptiveAction.Density(preset)) })
                    }
                } else if (status == AdaptiveStatus.PAUSED) {
                    DropdownMenuItem(text = { Text("重新适配") }, onClick = { choose(AdaptiveAction.Refit) })
                }
                DropdownMenuItem(text = { Text("还原电脑窗口") }, onClick = { choose(AdaptiveAction.Restore) })
            }
        }
    }
}

@Composable
private fun BoxScope.AdaptiveHint(status: AdaptiveStatus?, ready: Boolean, change: (AdaptiveAction) -> Unit) {
    val paused = status == AdaptiveStatus.PAUSED
    if (!paused && status != AdaptiveStatus.FULLSCREEN) return
    var shown by remember(status) { mutableStateOf(true) }
    LaunchedEffect(status) {
        if (!paused) {
            delay(5000)
            shown = false
        }
    }
    if (!shown) return
    Surface(Modifier.align(Alignment.BottomCenter).padding(12.dp).widthIn(max = 480.dp),
        shape = RoundedCornerShape(20.dp), color = Color(0xE617292F), contentColor = Color.White) {
        Row(Modifier.padding(horizontal = 14.dp, vertical = 6.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(if (paused) "电脑端已手动调整窗口，已暂停自适应" else "该窗口在电脑上处于原生全屏，保持原样显示",
                Modifier.weight(1f, fill = false), style = MaterialTheme.typography.bodyMedium)
            if (paused) TextButton({ change(AdaptiveAction.Refit) }, enabled = ready) { Text("重新适配") }
        }
    }
}
