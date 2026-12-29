package io.lanremoteapp.android

import android.app.Application
import android.content.Context
import android.content.SharedPreferences
import android.net.wifi.WifiManager
import android.os.Build
import androidx.annotation.Keep
import androidx.core.content.edit
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import io.lanremoteapp.android.nativebridge.NativeBridge
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

internal var SharedPreferences.gestureMode: GestureMode
    get() = GestureMode.saved(getString("gestureMode", null), getBoolean("direct", false))
    set(value) { edit { putString("gestureMode", value.name) } }

internal data class RemoteWindow(
    val video: VideoTarget,
    val title: String,
    val visible: Boolean,
    val role: String,
    val lifetime: Any = Any(),
) {
    val id get() = video.windowId
    constructor(data: JSONObject) : this(
        VideoTarget(data.getLong("window_id"), data.getLong("geometry_revision"),
            Dimensions(data.getInt("width"), data.getInt("height"))),
        data.text("title") ?: "窗口 ${data.getLong("window_id")}",
        data.optBoolean("visible", true), data.optString("role"),
    )
}

// A dialog may take focus or a resize may invalidate the picture before Compose sees the change.
// Only final button/key releases may follow the original window across that transition.
internal fun RemoteState.windowInput(origin: RemoteState, body: JSONObject): JSONObject? {
    val target = origin.current ?: return null
    if (!origin.canInput || !connected || epoch != origin.epoch || authorization != null) return null
    val window = windows.firstOrNull { it.lifetime === target.lifetime && it.id == target.id && it.visible } ?: return null
    if (!canInput || video != origin.video || presentation != origin.presentation) {
        if (body.opt("pressed") != false) return null
        when (body.optString("op")) {
            "send_pointer" -> {
                if (body.optInt("button") !in 1..3) return null
                body.put("x", body.getInt("x").coerceIn(0, window.video.size.width - 1))
                body.put("y", body.getInt("y").coerceIn(0, window.video.size.height - 1))
            }
            "send_key" -> Unit
            else -> return null
        }
    }
    return body.put("window_id", target.id)
}

internal data class RemoteState(
    val epoch: Long = 0,
    val connected: Boolean = false,
    val ended: Boolean = false,
    val status: String? = "连接中…",
    val notice: String? = null,
    val windows: List<RemoteWindow> = emptyList(),
    val selected: Long? = null,
    val picture: VideoTarget? = null,
    val presentation: Long = 0,
    val authorization: String? = null,
    val remoteOnly: Boolean = true,
    val concurrentWindow: Boolean = false,
    val systemAudio: Boolean = false,
    val audioTakeover: Boolean = false,
    val launchMode: String = "desktop",
    val extension: DisplayExtensionState? = null,
    val adaptive: AdaptiveWindows = AdaptiveWindows(),
) {
    val current get() = windows.firstOrNull { it.id == selected }
    val video get() = current?.takeIf { it.visible }?.video
    val canInput get() = connected && authorization == null && picture != null && picture == video
    val canTouchDisplay get() = canInput && extension?.inputEnabled == true && selected == 1L
    val canCopy get() = canInput && !remoteOnly
    private val isolatedApp get() = connected && launchMode == "isolated" && extension == null &&
        current?.role !in listOf("desktop", "session")
    val isolationBadge get() = if (isolatedApp) isolationName(concurrentWindow) else null
    val showActivation get() = concurrentWindow && isolatedApp
    val adaptiveId get() = video?.windowId?.takeIf {
        connected && adaptive.supported && current?.role !in listOf("desktop", "session")
    }
    fun acceptsLayout(origin: RemoteState) = adaptiveId != null && adaptiveId == origin.adaptiveId &&
        epoch == origin.epoch && current?.lifetime === origin.current?.lifetime && authorization == null
    fun sameClipboardOwner(origin: RemoteState) = canCopy && origin.canCopy && epoch == origin.epoch &&
        video == origin.video && presentation == origin.presentation
    val message get() = status ?: when {
        current == null -> "等待远端窗口…"
        !current!!.visible -> "窗口已隐藏，可在窗口列表恢复"
        picture == null -> "正在接收画面…"
        else -> authorization
    }

    fun onConnected(data: JSONObject, display: Boolean) = copy(
        connected = true, status = null, remoteOnly = display || data.opt("clipboard_remote_only") != false,
        concurrentWindow = data.opt("concurrent_window") == true,
        systemAudio = !display && data.opt("system_audio") == true,
        audioTakeover = !display && data.opt("system_audio") == true && data.opt("audio_takeover") == true,
        launchMode = if (display) "desktop" else data.launchMode(),
        adaptive = adaptive.connected(data),
    )

    fun activationCommand(origin: RemoteState): JSONObject? {
        if (!showActivation || !origin.showActivation) return null
        return windowInput(origin, op("focus").put("activate", true))
    }

    fun stopped(code: String?, nextEpoch: Long): RemoteState {
        val reason = when {
            code == "session_exited" && showActivation -> "并发隔离会话已结束，电脑端已收回或关闭窗口"
            code == null -> "已断开"
            else -> "已断开 · ${messageFor(code)}"
        }
        return RemoteState(epoch = nextEpoch, ended = true, status = reason)
    }

    fun withWindows(next: List<RemoteWindow>, preferred: Long? = selected): RemoteState {
        val active = next.firstOrNull { it.id == preferred && it.visible }
            ?: next.firstOrNull { it.visible } ?: next.firstOrNull()
        return copy(windows = next, selected = active?.id,
            picture = picture?.takeIf { active?.visible == true && active.video == it && current?.lifetime === active.lifetime })
    }
}

internal fun authorization(state: String) = when (state) {
    "ready" -> null
    "pending" -> messageFor("desktop_authorization_pending")
    "paused" -> messageFor("desktop_input_paused")
    "denied" -> messageFor("desktop_authorization_denied")
    else -> messageFor("input_unavailable")
}

@Suppress("DEPRECATION") // HIGH_PERF is the pre-Android 10 fallback.
private fun acquireStreamingWifiLock(app: Application): WifiManager.WifiLock? {
    val wifi = app.applicationContext.getSystemService(WifiManager::class.java) ?: return null
    val mode = if (Build.VERSION.SDK_INT >= 29) WifiManager.WIFI_MODE_FULL_LOW_LATENCY
        else WifiManager.WIFI_MODE_FULL_HIGH_PERF
    return wifi.createWifiLock(mode, "PaneFerry:low_latency").apply {
        setReferenceCounted(false)
        acquire()
    }
}

internal inline fun <L : Any> withStreamingWifiLock(acquire: () -> L?, release: (L) -> Unit, stream: () -> Unit) {
    val lock = try {
        acquire()
    } catch (_: RuntimeException) {
        // Wi-Fi service or permission unavailable. The session can still run.
        null
    }
    try {
        stream()
    } finally {
        try {
            if (lock != null) release(lock)
        } catch (_: RuntimeException) {
            // Losing the Wi-Fi service must not interrupt native session cleanup.
        }
    }
}

@Keep
internal class RemoteSession(private val app: Application, launch: Launch?) :
    ViewModel(), NativeBridge.Callbacks, H264SurfaceDecoder.Listener {
    val display = launch is Launch.Display
    val windowPeer = (launch as? Launch.Window)?.peer
    private val appLaunch = launch is Launch.Window && launch.target.optString("type") != "launch_desktop"
    val expired = launch == null
    private var pending = launch
    private val closed = AtomicBoolean()
    private val epoch = AtomicLong()
    // A live touch change invalidates queued pointers without losing frame acknowledgements.
    private val displayGeneration = AtomicLong()
    private val scrollGeneration = AtomicLong()
    private val preferences = app.getSharedPreferences("controls", Context.MODE_PRIVATE)
    var gestureMode: GestureMode
        get() = preferences.gestureMode
        set(value) { preferences.gestureMode = value }
    private val state = MutableStateFlow(RemoteState(adaptive = AdaptiveWindows(
        enabled = preferences.getBoolean("adaptive", false),
        preset = FieldDensity.from(preferences.getInt("fieldDensity", 100)),
    )))
    val ui = state.asStateFlow()
    private val handle = AtomicLong()
    private class Command(
        val epoch: Long,
        val body: JSONObject,
        val videoGeneration: CodecGeneration?,
        val displayGeneration: Long?,
        val scrollGeneration: Long?,
        val activationTarget: Any?,
    )
    private val commands = Channel<Command>(128)
    val decoder = H264SurfaceDecoder(this)

    // Open once, after the first Surface is ready. The ViewModel survives Activity rotation.
    override fun ready() {
        val launch = pending ?: return
        pending = null
        viewModelScope.launch(Dispatchers.IO) {
            if (closed.get()) return@launch
            var id = 0L
            try {
                id = PaneFerryClient.openOnIo(app, launch, this@RemoteSession)
                if (closed.get()) return@launch
                handle.set(id)
                withStreamingWifiLock({ acquireStreamingWifiLock(app) }, WifiManager.WifiLock::release) {
                    processCommands(id)
                }
            } catch (e: Exception) {
                if (e !is CancellationException) failed(e.message ?: "operation_failed")
            } finally {
                handle.set(0)
                if (id > 0) {
                    try {
                        PaneFerryClient.closeOnIo(id)
                    } catch (_: Exception) {
                        notice(messageFor("close_failed"))
                    }
                }
            }
        }
    }

    private suspend fun processCommands(id: Long) {
        for (command in commands) {
            if (closed.get()) break
            if (command.epoch != epoch.get()) continue
            if (command.displayGeneration != null && command.displayGeneration != displayGeneration.get()) continue
            if (command.scrollGeneration != null && command.scrollGeneration != scrollGeneration.get()) continue
            if (command.videoGeneration != null && !decoder.current(command.videoGeneration)) continue
            if (command.activationTarget != null) {
                val live = state.value
                if (!live.showActivation || !live.canInput || live.current?.lifetime !== command.activationTarget) continue
            }
            if (command.body.optString("op") == "resize" && !state.value.adaptive.canResize(
                    command.body.getLong("window_id"), command.body.optBoolean("force"))) continue
            try {
                PaneFerryClient.commandOnIo(id, command.body)
            } catch (e: Exception) {
                if (e is CancellationException) throw e
                if (command.epoch == epoch.get() && !closed.get()) {
                    if (command.body.optString("op") == "request_keyframe" && e.message == "unsupported_capability") {
                        failed("unsupported_capability")
                    } else notice(messageFor(e.message))
                }
            }
        }
    }

    @Keep
    override fun onVideoFrame(metaJson: String, annexB: ByteArray) {
        decoder.enqueue(metaJson, annexB)
    }

    @Keep
    override fun onEvent(eventJson: String) {
        // Invalidate pending input/feedback immediately, even if the decoder is in a codec call.
        val urgent = if (eventJson.length < 512 && (eventJson.contains("\"mobile.state\"") ||
            display && eventJson.contains("\"display.extension.input\""))) {
            try { JSONObject(eventJson) } catch (_: Exception) { null }
        } else null
        if (urgent?.optString("type") == "mobile.state" && urgent.optString("state") in listOf("reconnecting", "stopped")) {
            epoch.incrementAndGet()
            decoder.invalidate()
        }
        // Invalidate on revoke, even if an immediate re-grant is coalesced by StateFlow.
        // Repeating an existing grant must not interrupt a held button.
        if (display && urgent?.optString("type") == "display.extension.input" && urgent.opt("allow_input") != true) {
            displayGeneration.incrementAndGet()
        }
        val generation = displayGeneration.get()
        decoder.post { event(urgent ?: JSONObject(eventJson), generation) }
    }

    private fun event(data: JSONObject, generation: Long) {
        if (closed.get()) return
        val old = state.value
        when (data.getString("type")) {
            "session.snapshot" -> {
                val next = data.objects("windows", ::RemoteWindow)
                val extension = if (display) DisplayExtensionState(data.getJSONArray("windows").getJSONObject(0), generation)
                    else null
                val layout = old.adaptive.snapshot(data, appLaunch)
                val fresh = RemoteState(epoch = epoch.get(), status = old.status, extension = extension, adaptive = layout)
                    .withWindows(next, old.selected)
                state.value = fresh
                decoder.select(fresh.video)
            }
            "display.extension.input" -> if (display) {
                state.update { it.copy(extension = it.extension?.copy(
                    inputEnabled = data.opt("allow_input") == true, generation = generation)) }
            }
            "mobile.state" -> when (data.getString("state")) {
                "connected", "reconnected" -> state.update { it.onConnected(data, display) }
                "reconnecting" -> {
                    state.value = RemoteState(epoch = epoch.get(), status = "断线重连中…", selected = old.selected,
                        adaptive = old.adaptive.disconnected())
                    decoder.select(null)
                }
                "stopped" -> finish(data.text("code"))
            }
            "window.adaptive.state" -> {
                val id = data.getLong("window_id")
                if (old.windows.any { it.id == id }) {
                    state.update { it.copy(adaptive = it.adaptive.event(id, data.getString("state"))) }
                }
            }
            "window.created", "window.metadata", "window.destroyed" -> {
                val id = data.getLong("window_id")
                val removed = data.getString("type") == "window.destroyed"
                val created = data.getString("type") == "window.created"
                val list = old.windows.toMutableList()
                val index = list.indexOfFirst { it.id == id }
                if (removed) {
                    if (index >= 0) list.removeAt(index)
                } else {
                    val window = RemoteWindow(data)
                    if (index < 0) list.add(window)
                    else list[index] = if (created) window else window.copy(lifetime = list[index].lifetime)
                }
                val prefer = if (created && data.optString("role") == "dialog") id else old.selected
                val layout = if (removed || created) old.adaptive.forget(id) else old.adaptive
                val next = old.copy(adaptive = layout).withWindows(list, prefer)
                state.value = next
                val replaced = created && index >= 0 && old.selected == id && next.selected == id
                decoder.select(next.video, forceRefresh = replaced || (old.selected != next.selected && next.selected != id))
            }
            "input.authorization" -> {
                val reason = authorization(data.getString("state"))
                val next = epoch.incrementAndGet()
                state.update { it.copy(epoch = next, authorization = reason) }
            }
            "error" -> notice(messageFor(data.text("code")))
        }
    }

    fun select(id: Long) {
        if (display) return
        val expected = epoch.get()
        decoder.post {
            val current = state.value
            if (expected == current.epoch && current.connected && current.authorization == null &&
                current.windows.any { it.id == id }) {
                send(current, op("focus_window").put("window_id", id))
                val next = current.copy(selected = id, picture = null)
                state.value = next
                decoder.select(next.video, forceRefresh = true)
            }
        }
    }

    fun activate(origin: RemoteState) {
        if (display) return
        val current = state.value
        send(current, current.activationCommand(origin) ?: return)
    }

    private fun send(snapshot: RemoteState, body: JSONObject, videoGeneration: CodecGeneration? = null) {
        if (closed.get() || !snapshot.connected || snapshot.epoch != epoch.get()) return
        val grant = if (display && body.optString("op") != "ack_frame") {
            if (body.optString("op") != "send_pointer" || body.optLong("window_id") != 1L) return
            snapshot.extension?.takeIf { it.inputEnabled && it.generation == displayGeneration.get() }?.generation ?: return
        } else null
        val scroll = if (!display && body.optInt("button") in 4..7) scrollGeneration.get() else null
        val activation = if (body.opt("activate") == true) snapshot.current?.lifetime ?: return else null
        val command = Command(snapshot.epoch, body, videoGeneration, grant, scroll, activation)
        if (!commands.trySend(command).isSuccess && !closed.get()) {
            failed("input_queue_full")
        }
    }

    fun displayPointer(origin: RemoteState, pointer: DisplayPointer) {
        val current = state.value
        if (display && current.acceptsDisplayPointer(origin, pointer)) send(current, pointer.command())
    }

    fun stopScroll() {
        scrollGeneration.incrementAndGet()
    }

    fun input(origin: RemoteState, body: JSONObject) {
        if (display) return
        val snapshot = state.value
        send(snapshot, snapshot.windowInput(origin, body) ?: return)
    }

    // Serialize with metadata and local takeover. Never retarget a delayed rotation or a manual force.
    fun adapt(origin: RemoteState, viewport: AdaptiveViewport, action: AdaptiveAction) {
        val id = origin.adaptiveId ?: return
        decoder.post {
            val current = state.value
            if (display || closed.get() || origin.epoch != epoch.get() || !current.acceptsLayout(origin)) return@post
            val change = current.adaptive.plan(id, viewport, action) ?: return@post
            state.update { it.copy(adaptive = change.next) }
            if (action != AdaptiveAction.Follow && action != AdaptiveAction.Refit) {
                preferences.edit {
                    putBoolean("adaptive", change.next.enabled)
                    putInt("fieldDensity", change.next.preset.percent)
                }
            }
            send(current, change.command)
        }
    }

    fun paste(read: () -> String?) {
        val snapshot = state.value
        if (display || !snapshot.canCopy || snapshot.epoch != epoch.get() || closed.get()) return
        val text = read()
        if (text == null || !validText(text)) {
            notice(messageFor("invalid_text"))
            return
        }
        send(snapshot, op("paste_clipboard").put("window_id", snapshot.selected).put("text", text))
    }

    suspend fun copy(localVersion: () -> Long?, write: (String) -> Unit) {
        val snapshot = state.value
        val id = handle.get()
        fun allowed() = !display && !closed.get() && snapshot.epoch == epoch.get() &&
            id != 0L && id == handle.get() && state.value.sameClipboardOwner(snapshot)
        if (!allowed()) return
        try {
            val before = localVersion()
            // A copy may wait up to 3 seconds. Never hold up input, video acknowledgements or close.
            val text = withContext(Dispatchers.IO) {
                if (!allowed()) return@withContext null
                val body = op("copy_clipboard").put("window_id", snapshot.selected)
                JSONObject(PaneFerryClient.commandOnIo(id, body)).getString("text")
            } ?: return
            if (allowed() && validText(text) && before == localVersion()) write(text)
        } catch (e: Exception) {
            if (e is CancellationException) throw e
            if (allowed()) notice(messageFor(e.message))
        }
    }

    override fun acknowledge(frameId: Long, generation: CodecGeneration) {
        send(state.value, op("ack_frame").put("frame_id", frameId), generation)
    }

    override fun requestKeyframe(windowId: Long) {
        if (!display) send(state.value, op("request_keyframe").put("window_id", windowId))
    }

    override fun picture(target: VideoTarget?) {
        if (target == null) stopScroll()
        state.update { it.copy(picture = target, presentation = it.presentation + 1) }
    }

    fun notice(text: String?) {
        state.update { it.copy(notice = text) }
    }

    override fun failed(code: String) = finish(code)

    fun finish(code: String? = null) {
        if (!closed.compareAndSet(false, true)) return
        val next = epoch.incrementAndGet()
        commands.cancel()
        decoder.stop()
        state.update { it.stopped(code, next) }
    }

    override fun onCleared() = finish()
}
