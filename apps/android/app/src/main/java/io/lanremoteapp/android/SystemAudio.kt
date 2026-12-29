package io.lanremoteapp.android

import android.app.Application
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.SharedPreferences
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.widget.Toast
import androidx.core.content.edit
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.json.JSONObject

internal enum class AudioPhase { CONNECTING, PLAYING, RECONNECTING, PAUSED, FAILED, UNSUPPORTED }

internal enum class AudioMode(val wire: String) {
    LISTEN("listen"), TAKEOVER("takeover");

    fun command() = op("set_audio_mode").put("mode", wire)

    companion object {
        fun saved(value: String?) = if (value == TAKEOVER.wire) TAKEOVER else LISTEN
    }
}

internal var SharedPreferences.defaultAudioMode: AudioMode
    get() = AudioMode.saved(getString("audioMode", null))
    set(value) { edit { putString("audioMode", value.wire) } }

internal data class AudioUpdate(
    val phase: AudioPhase,
    val mode: AudioMode = AudioMode.LISTEN,
    val takeoverSupported: Boolean = false,
    val notice: String? = null,
)

internal fun audioUpdate(event: JSONObject): AudioUpdate? {
    if (event.optString("type") != "mobile.audio") return null
    return when (event.optString("state")) {
        "connected", "reconnected", "mode_changed" -> {
            val reason = event.optString("reason")
            val notice = when (reason) {
                "local_override" -> "电脑端已恢复本机外放，已切回双端收听"
                "reclaimed" -> "电脑端已收回扬声器，已切回双端收听"
                "busy" -> "已有其他设备接管此电脑声音，当前为双端收听"
                "unsupported" -> "此电脑暂不支持静音接管，当前为双端收听"
                else -> null
            }
            val supported = event.opt("takeover_supported") == true && reason != "unsupported"
            val mode = if (supported && notice == null && event.opt("mode") == AudioMode.TAKEOVER.wire)
                AudioMode.TAKEOVER else AudioMode.LISTEN
            AudioUpdate(AudioPhase.PLAYING, mode, supported, notice)
        }
        "reconnecting" -> AudioUpdate(AudioPhase.RECONNECTING)
        "stopped" -> AudioUpdate(if (event.optString("code") == "unsupported_capability")
            AudioPhase.UNSUPPORTED else AudioPhase.FAILED)
        else -> null
    }
}

internal data class AudioSource(
    val id: String,
    val name: String,
    val phase: AudioPhase,
    val mode: AudioMode = AudioMode.LISTEN,
    val takeoverSupported: Boolean = false,
    val notice: String? = null,
) {
    val canSwitch get() = takeoverSupported && (phase == AudioPhase.PLAYING || phase == AudioPhase.PAUSED)
    val label get() = when (phase) {
        AudioPhase.CONNECTING -> "正在连接 ${name} 的系统声音"
        AudioPhase.PLAYING -> if (mode == AudioMode.TAKEOVER) "已接管 $name 声音" else "正在收听 $name 声音"
        AudioPhase.RECONNECTING -> "${name} 的系统声音已断开，正在重连"
        AudioPhase.PAUSED -> "${name} 的系统声音已暂停"
        else -> "${name} 的系统声音不可用"
    }
}

internal interface AudioStream {
    fun start()
    fun setMode(mode: AudioMode)
    fun pause(paused: Boolean)
    fun close()
}

internal interface MediaFocus {
    fun acquire(pause: (Boolean) -> Unit, stop: () -> Unit): Boolean
    fun release()
}

/** Main-thread owner. Changing the selected computer or video window is not a playback command. */
internal class SystemAudio(
    private val focus: MediaFocus,
    private val warn: (String) -> Unit,
    private val schedule: (Long, () -> Unit) -> Unit = { delay, action ->
        Handler(Looper.getMainLooper()).postDelayed(action, delay)
    },
    private val create: (String, (AudioUpdate) -> Unit) -> AudioStream,
) {
    private class Playing(var source: AudioSource) {
        lateinit var stream: AudioStream
    }

    private val players = linkedMapOf<String, Playing>()
    private val current = MutableStateFlow<List<AudioSource>>(emptyList())
    val sources = current.asStateFlow()
    private var paused = false

    fun enable(id: String, name: String, supported: Boolean, takeoverSupported: Boolean = false,
               mode: AudioMode = AudioMode.LISTEN) {
        if (!supported || id in players) return
        if (players.isEmpty() && !focus.acquire(::pause, ::stopAll)) {
            warn("无法取得音频焦点，请稍后重试")
            return
        }
        val player = Playing(AudioSource(id, name, AudioPhase.CONNECTING, takeoverSupported = takeoverSupported))
        val requested = if (takeoverSupported) mode else AudioMode.LISTEN
        val request = JSONObject().put("peer_id", id).put("mode", requested.wire)
        player.stream = create(request.toString()) { update ->
            // A closing worker may report stopped after the same peer was re-enabled.
            if (players[id] === player) {
                val phase = update.phase
                if (phase == AudioPhase.FAILED || phase == AudioPhase.UNSUPPORTED) {
                    stop(id)
                    warn(if (phase == AudioPhase.UNSUPPORTED) "电脑暂不支持系统声音，请刷新工作台"
                        else "电脑声音已停止，请检查网络和播放设备后重试")
                } else {
                    val source = AudioSource(id, name, phase, update.mode, update.takeoverSupported, update.notice)
                    player.source = source
                    publish()
                    if (source.notice != null) schedule(4000) {
                        // A new event, even with the same reason, gets a fresh timeout.
                        if (players[id]?.source === source) {
                            player.source = source.copy(notice = null)
                            publish()
                        }
                    }
                }
            }
        }
        players[id] = player
        publish()
        if (paused) player.stream.pause(true)
        player.stream.start()
    }

    fun setMode(peerId: String, mode: AudioMode) {
        val player = players[peerId] ?: return
        if (!player.source.canSwitch) return
        // Only the host can confirm the mode, including a forced return to listen.
        player.source = player.source.copy(notice = null)
        publish()
        player.stream.setMode(mode)
    }

    fun stop(id: String) {
        val player = players.remove(id) ?: return
        player.stream.close()
        if (players.isEmpty()) {
            paused = false
            focus.release()
        }
        publish()
    }

    fun stopAll() = players.keys.toList().forEach(::stop)

    fun keepPaired(ids: Set<String>) = players.keys.filterNot(ids::contains).forEach(::stop)

    private fun pause(value: Boolean) {
        if (paused == value || players.isEmpty()) return
        paused = value
        players.values.forEach { it.stream.pause(value) }
        publish()
    }

    private fun publish() {
        current.value = players.values.map {
            if (paused) it.source.copy(phase = AudioPhase.PAUSED) else it.source
        }
    }
}

class PaneFerryApplication : Application(), DefaultLifecycleObserver {
    internal val audio by lazy {
        val attributes = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()
        SystemAudio(AndroidMediaFocus(this, attributes),
            { Toast.makeText(this, it, Toast.LENGTH_SHORT).show() },
        ) { request, report -> SystemAudioPlayer(this, request, attributes, report) }
    }

    override fun onCreate() {
        super<Application>.onCreate()
        ProcessLifecycleOwner.get().lifecycle.addObserver(this)
    }

    // Process lifecycle survives rotation and moving between activities. There
    // is no background audio service or persisted permission to resume listening.
    override fun onStop(owner: LifecycleOwner) = audio.stopAll()
}

internal val Context.systemAudio get() = (applicationContext as PaneFerryApplication).audio

private class AndroidMediaFocus(
    private val app: Application,
    private val attributes: AudioAttributes,
) : MediaFocus {
    private val manager = app.getSystemService(AudioManager::class.java)
    private var request: AudioFocusRequest? = null
    private var receiver: BroadcastReceiver? = null

    override fun acquire(pause: (Boolean) -> Unit, stop: () -> Unit): Boolean {
        val audio = manager ?: return false
        lateinit var next: AudioFocusRequest
        val listener = AudioManager.OnAudioFocusChangeListener { change ->
            if (request === next) when (change) {
                AudioManager.AUDIOFOCUS_LOSS -> stop()
                AudioManager.AUDIOFOCUS_LOSS_TRANSIENT, AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> pause(true)
                AudioManager.AUDIOFOCUS_GAIN -> pause(false)
            }
        }
        next = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(attributes)
            .setWillPauseWhenDucked(true)
            .setOnAudioFocusChangeListener(listener, Handler(Looper.getMainLooper()))
            .build()
        val noisy = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                // Do not let private audio spill onto the speaker after unplugging a headset.
                if (request === next && intent.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY) stop()
            }
        }
        return try {
            if (audio.requestAudioFocus(next) != AudioManager.AUDIOFOCUS_REQUEST_GRANTED) return false
            request = next
            val filter = IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY)
            if (Build.VERSION.SDK_INT >= 33) app.registerReceiver(noisy, filter, Context.RECEIVER_NOT_EXPORTED)
            else app.registerReceiver(noisy, filter)
            receiver = noisy
            true
        } catch (_: RuntimeException) {
            release()
            false
        }
    }

    override fun release() {
        val old = request
        request = null
        receiver?.let { runCatching { app.unregisterReceiver(it) } }
        receiver = null
        if (old != null) runCatching { manager?.abandonAudioFocusRequest(old) }
    }
}
