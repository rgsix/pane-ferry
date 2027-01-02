package io.lanremoteapp.android

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.os.Build
import android.os.Bundle
import android.os.PersistableBundle
import android.view.KeyEvent
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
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
        val imeBottom = ime.getBottom(density)
        // Keep the remote video at full size when the soft keyboard opens; Viewport shifts
        // the focused input region above the keyboard instead of shrinking the whole picture.
        VideoStage(session, state, Modifier.fillMaxSize().displayCutoutPadding()
            .onSizeChanged { host = stableHost(host, Dimensions(it.width, it.height), imeBottom > 0) }
            .onPreviewKeyEvent { controls.hardware(it.nativeKeyEvent) }, transform,
            imeInset = imeBottom, imeFocusY = controls.lastPointerY) { _, area ->
            AndroidView(factory = { controls }, modifier = Modifier.fillMaxSize()) { view ->
                view.bind(state, area, gesture, rate, toggle) { transform = it }
            }
            val audio by application.systemAudio.sources.collectAsStateWithLifecycle()
            val peer = session.windowPeer
            val source = audio.firstOrNull { it.id == peer?.id }
            val zoomed = transform.zoom > 1.05f
            val resetZoom = { transform = ZoomState() }
            if (!expanded) {
                Column(Modifier.align(Alignment.BottomCenter).imePadding().safeDrawingPadding().padding(8.dp).widthIn(max = 480.dp),
                    horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (id != null) key(state.current?.lifetime) { AdaptiveHint(state.adaptive.states[id], ready, change) }
                    AudioBanners(Modifier.heightIn(max = 56.dp))
                }
                // Keep the draggable control above the keyboard and clear of audio banners.
                Box(Modifier.fillMaxSize().imePadding().padding(bottom = if (audio.isEmpty()) 0.dp else 62.dp)) {
                    FloatingHandle(state, source, zoomed, toggle, resetZoom)
                }
            } else {
                val dismiss = { expanded = false }
                Box(Modifier.fillMaxSize().imePadding()) {
                    ControlSheet(state, zoomed, resetZoom, dismiss,
                        activate = { session.activate(state); dismiss() }, disconnect = ::leave) {
                        AudioBanners(exceptPeer = peer?.id?.takeIf { state.systemAudio })
                        ControlActions(
                            state, source, gesture, rate,
                            selectGesture = {
                                controls.releaseInput()
                                gesture = it
                                session.gestureMode = it
                            },
                            sensitivity = { rate = it },
                            keyboardVisible = imeBottom > 0,
                            ready = ready && viewport != null,
                            change = change, dismiss = dismiss,
                        )
                    }
                }
            }
        }
    }

    @Composable
    private fun ControlActions(
        state: RemoteState,
        source: AudioSource?,
        gesture: GestureMode,
        rate: Float,
        selectGesture: (GestureMode) -> Unit,
        sensitivity: (Float) -> Unit,
        keyboardVisible: Boolean,
        ready: Boolean,
        change: (AdaptiveAction) -> Unit,
        dismiss: () -> Unit,
    ) {
        var group by remember { mutableStateOf<ControlGroup?>(null) }
        fun toggle(target: ControlGroup) {
            group = if (group == target) null else target
        }
        val id = state.adaptiveId
        val peer = session.windowPeer
        val canChooseWindow = state.windows.size > 1 || state.current?.visible == false
        val landscape = LocalConfiguration.current.orientation == Configuration.ORIENTATION_LANDSCAPE
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            ControlTile(UiIcons.Keyboard, "键盘", active = keyboardVisible, enabled = state.canInput) {
                dismiss()
                if (keyboardVisible) WindowCompat.getInsetsController(window, window.decorView).hide(WindowInsetsCompat.Type.ime())
                else controls.keyboard()
            }
            ControlTile(if (gesture == GestureMode.TRACKPAD) UiIcons.Mouse else UiIcons.Touch,
                "手势模式", gesture.title, active = group == ControlGroup.Gestures) {
                toggle(ControlGroup.Gestures)
            }
            ControlTile(UiIcons.Rotate, if (landscape) "竖屏" else "横屏") {
                requestedOrientation = if (landscape) ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
                    else ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            }
        }
        if ((state.systemAudio && peer != null) || id != null || canChooseWindow) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                if (state.systemAudio && peer != null) {
                    ControlTile(if (source == null) UiIcons.VolumeOff else UiIcons.VolumeUp,
                        "电脑声音", source?.statusLabel ?: "已关闭", active = source != null) {
                        if (source != null) application.systemAudio.stop(peer.id)
                        else {
                            val defaultMode = application.getSharedPreferences("controls", MODE_PRIVATE).defaultAudioMode
                            application.systemAudio.enable(peer.id, peer.name, state.systemAudio, state.audioTakeover, defaultMode)
                        }
                    }
                }
                if (id != null) {
                    ControlTile(UiIcons.Fit, "显示适配", state.adaptive.description(id),
                        active = group == ControlGroup.Layout || state.adaptive.enabledFor(id), enabled = ready) {
                        toggle(ControlGroup.Layout)
                    }
                }
                if (canChooseWindow) {
                    ControlTile(UiIcons.Windows, "切换窗口", "${state.windows.size} 个窗口", active = group == ControlGroup.Windows) {
                        toggle(ControlGroup.Windows)
                    }
                }
            }
        }
        if (state.systemAudio && source != null) {
            AudioModeOptions(source) { application.systemAudio.setMode(source.id, it) }
        }
        when (group) {
            ControlGroup.Gestures -> ExpandedGroup(ControlGroup.Gestures) {
                GestureOptions(gesture, selectGesture, rate, sensitivity)
            }
            ControlGroup.Layout -> if (id != null) ExpandedGroup(ControlGroup.Layout) {
                LayoutOptions(state.adaptive, id, ready, change)
            }
            ControlGroup.Windows -> if (canChooseWindow) ExpandedGroup(ControlGroup.Windows) {
                WindowOptions(state) {
                    controls.releaseInput()
                    session.select(it)
                    dismiss()
                }
            }
            else -> Unit
        }
        val keys = group == ControlGroup.Keys
        Surface({ toggle(ControlGroup.Keys) }, shape = RoundedCornerShape(14.dp), color = PaneDark.surfaceContainerHigh) {
            Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(horizontal = 14.dp),
                verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Icon(UiIcons.Paste, null, Modifier.size(19.dp))
                Text("快捷键与剪贴板", Modifier.weight(1f), style = MaterialTheme.typography.labelLarge)
                if (controls.sticky.isNotEmpty()) Text("已按下 ${controls.sticky.size} 键", color = PaneDark.primary,
                    style = MaterialTheme.typography.labelSmall)
                Icon(UiIcons.ExpandMore, if (keys) "收起" else "展开", Modifier.rotate(if (keys) 180f else 0f))
            }
        }
        if (keys) ExpandedGroup(ControlGroup.Keys) {
            KeyboardShortcuts(controls, state.canInput)
            if (state.connected && state.remoteOnly) Muted("仅限远端剪贴板")
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                ClipboardButtons(state)
            }
        }
    }

    @Composable
    private fun RowScope.ClipboardButtons(state: RemoteState) {
        var copying by remember { mutableStateOf(false) }
        val scope = rememberCoroutineScope()
        FilledTonalButton({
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
        }, Modifier.weight(1f), enabled = state.canCopy && !copying) {
            ActionLabel(UiIcons.Copy, if (copying) "复制中…" else "复制")
        }
        FilledTonalButton({
            session.paste {
                try {
                    val clip = getSystemService(ClipboardManager::class.java)?.primaryClip
                    clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text?.toString()
                } catch (_: SecurityException) {
                    null
                }
            }
        }, Modifier.weight(1f), enabled = state.canCopy) { ActionLabel(UiIcons.Paste, "粘贴") }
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
private fun AdaptiveHint(status: AdaptiveStatus?, ready: Boolean, change: (AdaptiveAction) -> Unit) {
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
    Surface(Modifier.widthIn(max = 480.dp), border = FloatingBorder,
        shape = RoundedCornerShape(20.dp), color = FloatingNavy, contentColor = Color.White) {
        Row(Modifier.padding(horizontal = 14.dp, vertical = 6.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(if (paused) "电脑端已手动调整窗口，已暂停自适应" else "该窗口在电脑上处于原生全屏，保持原样显示",
                Modifier.weight(1f, fill = false), style = MaterialTheme.typography.bodyMedium)
            if (paused) TextButton({ change(AdaptiveAction.Refit) }, enabled = ready) { Text("重新适配") }
        }
    }
}
