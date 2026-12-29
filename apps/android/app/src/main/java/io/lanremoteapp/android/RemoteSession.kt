package io.lanremoteapp.android

import android.app.Application
import android.content.Context
import android.net.wifi.WifiManager
import android.os.Build
import androidx.annotation.Keep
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

internal data class RemoteWindow(
    val video: VideoTarget,
    val title: String,
    val visible: Boolean,
    val role: String,
) {
    val id get() = video.windowId
    constructor(data: JSONObject) : this(
        VideoTarget(data.getLong("window_id"), data.getLong("geometry_revision"),
            Dimensions(data.getInt("width"), data.getInt("height"))),
        data.text("title") ?: "窗口 ${data.getLong("window_id")}",
        data.optBoolean("visible", true), data.optString("role"),
    )
}

internal data class RemoteState(
    val epoch: Long = 0,
    val connected: Boolean = false,
    val status: String? = "连接中…",
    val notice: String? = null,
    val windows: List<RemoteWindow> = emptyList(),
    val selected: Long? = null,
    val picture: VideoTarget? = null,
    val presentation: Long = 0,
    val authorization: String? = null,
    val remoteOnly: Boolean = true,
    val extension: DisplayExtensionState? = null,
    val adaptive: AdaptiveWindows = AdaptiveWindows(),
) {
    val current get() = windows.firstOrNull { it.id == selected }
    val video get() = current?.takeIf { it.visible }?.video
    val canInput get() = connected && authorization == null && picture != null && picture == video
    val canTouchDisplay get() = canInput && extension?.inputEnabled == true && selected == 1L
    val canCopy get() = canInput && !remoteOnly
    val adaptiveId get() = video?.windowId?.takeIf {
        connected && adaptive.supported && current?.role !in listOf("desktop", "session")
    }
    fun sameClipboardOwner(origin: RemoteState) = canCopy && origin.canCopy && epoch == origin.epoch &&
        video == origin.video && presentation == origin.presentation
    val message get() = status ?: when {
        current == null -> "等待远端窗口…"
        !current!!.visible -> "窗口已隐藏，可在窗口列表恢复"
        picture == null -> "正在接收画面…"
        else -> authorization
    }

    fun withWindows(next: List<RemoteWindow>, preferred: Long? = selected): RemoteState {
        val active = next.firstOrNull { it.id == preferred && it.visible }
            ?: next.firstOrNull { it.visible } ?: next.firstOrNull()
        return copy(windows = next, selected = active?.id,
            picture = picture?.takeIf { active?.visible == true && active.video == it })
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
    private val appLaunch = launch is Launch.Window && launch.target.optString("type") != "launch_desktop"
    val defaultDirect = (launch as? Launch.Window)?.direct == true
    val expired = launch == null
    private var pending = launch
    private val closed = AtomicBoolean()
    private val epoch = AtomicLong()
    // A live touch change invalidates queued pointers without losing frame acknowledgements.
    private val displayGeneration = AtomicLong()
    private val preferences = app.getSharedPreferences("controls", Context.MODE_PRIVATE)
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
            if (command.videoGeneration != null && !decoder.current(command.videoGeneration)) continue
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
                "connected", "reconnected" -> state.update {
                    it.copy(connected = true, status = null, remoteOnly = display || data.opt("clipboard_remote_only") != false,
                        adaptive = it.adaptive.connected(data))
                }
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
                val list = old.windows.toMutableList()
                val index = list.indexOfFirst { it.id == id }
                if (removed) {
                    if (index >= 0) list.removeAt(index)
                } else {
                    val window = RemoteWindow(data)
                    if (index >= 0) list[index] = window else list.add(window)
                }
                val prefer = if (data.getString("type") == "window.created" && data.optString("role") == "dialog") id else old.selected
                val layout = if (removed || data.getString("type") == "window.created") old.adaptive.forget(id)
                    else old.adaptive
                val next = old.copy(adaptive = layout).withWindows(list, prefer)
                state.value = next
                decoder.select(next.video, forceRefresh = old.selected != next.selected && next.selected != id)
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

    private fun send(snapshot: RemoteState, body: JSONObject, videoGeneration: CodecGeneration? = null) {
        if (closed.get() || !snapshot.connected || snapshot.epoch != epoch.get()) return
        val grant = if (display && body.optString("op") != "ack_frame") {
            if (body.optString("op") != "send_pointer" || body.optLong("window_id") != 1L) return
            snapshot.extension?.takeIf { it.inputEnabled && it.generation == displayGeneration.get() }?.generation ?: return
        } else null
        if (!commands.trySend(Command(snapshot.epoch, body, videoGeneration, grant)).isSuccess && !closed.get()) {
            failed("input_queue_full")
        }
    }

    fun displayPointer(origin: RemoteState, pointer: DisplayPointer) {
        val current = state.value
        if (display && current.acceptsDisplayPointer(origin, pointer)) send(current, pointer.command())
    }

    fun input(target: VideoTarget, expectedEpoch: Long, body: JSONObject) {
        val snapshot = state.value
        if (display || expectedEpoch != snapshot.epoch || target != snapshot.video || !snapshot.canInput) return
        send(snapshot, body.put("window_id", target.windowId))
    }

    // Serialize with metadata and local takeover. Never retarget a delayed rotation or a manual force.
    fun adapt(id: Long, expectedEpoch: Long, viewport: AdaptiveViewport, action: AdaptiveAction) {
        decoder.post {
            val current = state.value
            if (display || closed.get() || expectedEpoch != epoch.get() || current.epoch != expectedEpoch ||
                current.adaptiveId != id || current.authorization != null) return@post
            val change = current.adaptive.plan(id, viewport, action) ?: return@post
            state.update { it.copy(adaptive = change.next) }
            if (action != AdaptiveAction.Follow && action != AdaptiveAction.Refit) {
                preferences.edit().putBoolean("adaptive", change.next.enabled)
                    .putInt("fieldDensity", change.next.preset.percent).apply()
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
        state.update { it.copy(picture = target, presentation = it.presentation + 1) }
    }

    fun notice(text: String?) {
        state.update { it.copy(notice = text) }
    }

    override fun failed(code: String) = finish(code)

    fun finish(code: String? = null) {
        if (!closed.compareAndSet(false, true)) return
        epoch.incrementAndGet()
        commands.cancel()
        decoder.stop()
        val reason = code?.let { "已断开 · ${messageFor(it)}" } ?: "已断开"
        state.value = RemoteState(status = reason)
    }

    override fun onCleared() = finish()
}
